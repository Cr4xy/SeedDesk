//! Accepted-job attention, owned by the replaceable generation. Only the
//! ledger crosses a reload; the finite scheduler worker and its channels do not.
//! No idle queue discovery, submission, mutation or recurring disk write.
use seeddesk_printing::{
    AttentionTracker, Client, Error, Job, JobAttention, JobIdentity, Printer, Retirement,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::{Duration, Instant},
};

static MESSAGES: seeddesk_locale::messages::Catalog = seeddesk_locale::messages::Catalog::new(
    "printing-attention",
    include_str!("printing_attention.en.json"),
    include_str!("printing_attention.de.json"),
)
.with_translations(&[
    ("fr", include_str!("printing_attention.fr.json")),
    ("es", include_str!("printing_attention.es.json")),
    ("pt_BR", include_str!("printing_attention.pt_BR.json")),
    ("it", include_str!("printing_attention.it.json")),
    ("nl", include_str!("printing_attention.nl.json")),
    ("pl", include_str!("printing_attention.pl.json")),
    ("ru", include_str!("printing_attention.ru.json")),
    ("uk", include_str!("printing_attention.uk.json")),
    ("tr", include_str!("printing_attention.tr.json")),
    ("zh_CN", include_str!("printing_attention.zh_CN.json")),
    ("ko", include_str!("printing_attention.ko.json")),
    ("ja", include_str!("printing_attention.ja.json")),
]);

pub fn display_name(name: &str, id: u32, language: seeddesk_locale::Language) -> String {
    if !name.is_empty() {
        return name.to_owned();
    }
    MESSAGES
        .format(language, "job", &[("id", &id.to_string())], None)
        .unwrap_or_else(|error| error)
}

pub fn unavailable_status(language: seeddesk_locale::Language) -> String {
    MESSAGES
        .text(language, "unavailable")
        .map(str::to_owned)
        .unwrap_or_else(|error| error)
}

pub fn attention_status(
    state: seeddesk_printing::StatePresentation,
    language: seeddesk_locale::Language,
) -> String {
    use seeddesk_printing::{StateBase, StateReason};
    let key = match state.base {
        StateBase::Ready => "ready",
        StateBase::Queued => "queued",
        StateBase::Held => "held",
        StateBase::Printing => "printing",
        StateBase::Stopped => "stopped",
        StateBase::QueueStopped => "queue_stopped",
        StateBase::Cancelled => "cancelled",
        StateBase::Failed => "failed",
        StateBase::Completed => "completed",
        StateBase::Unavailable => "unavailable",
    };
    let base = MESSAGES.static_text(language, key);
    let Some(reason) = state.reason else {
        return base.to_owned();
    };
    let key = match reason {
        StateReason::Offline => "offline",
        StateReason::Authentication => "authentication",
        StateReason::PaperEmpty => "paper_empty",
        StateReason::PaperJam => "paper_jam",
        StateReason::SupplyEmpty => "supply_empty",
        StateReason::Unsupported => "unsupported",
        StateReason::Resume => "resume",
        StateReason::Failed => "failure_detail",
    };
    let reason = MESSAGES.static_text(language, key);
    MESSAGES
        .format(
            language,
            "with_reason",
            &[("state", base), ("reason", reason)],
            None,
        )
        .unwrap_or_else(|error| error)
}

// A batch limits transient worker/IPC work, never the number or size of real jobs.
const POLL_BATCH: usize = 32;
const SAMPLE: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const IN_FLIGHT_WAKE: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    tracker: AttentionTracker,
    unavailable: BTreeSet<JobIdentity>,
    #[serde(with = "identity_names")]
    names: BTreeMap<JobIdentity, String>,
}

mod identity_names {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        names: &BTreeMap<JobIdentity, String>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        names.iter().collect::<Vec<_>>().serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<JobIdentity, String>, D::Error> {
        Ok(Vec::<(JobIdentity, String)>::deserialize(deserializer)?
            .into_iter()
            .collect())
    }
}

/// Trusted accepted-submit hook. Unverified application IDs use registration
/// below and never enter this ledger until an own-current-job lookup succeeds.
/// Acceptance is already final: callers must never resubmit on a relay failure.
pub fn register(ledger: &mut Ledger, identity: JobIdentity) -> Result<(), Error> {
    ledger.tracker.track(identity)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Registration {
        request: u64,
        registered: bool,
    },
    Attention(JobAttention),
    ProviderUnavailable {
        identity: JobIdentity,
        error: Error,
    },
    ProviderRecovered {
        identity: JobIdentity,
    },
    Retired {
        identity: JobIdentity,
        reason: Retirement,
    },
}

#[derive(Debug, Default)]
pub struct Observation {
    admissions: Vec<Admission>,
    jobs: BTreeMap<JobIdentity, Result<Job, Error>>,
    printers: BTreeMap<String, Result<Printer, Error>>,
}

#[derive(Debug)]
struct Admission {
    requests: Vec<u64>,
    identity: JobIdentity,
    result: Result<Job, Error>,
}

impl Ledger {
    pub fn is_idle(&self) -> bool {
        self.tracker.is_idle()
    }

    pub fn accept(&mut self, mut observation: Observation) -> Vec<Event> {
        let mut events = Vec::new();
        for admission in observation.admissions {
            let registered = admission
                .result
                .and_then(|job| {
                    if JobIdentity::from(&job) != admission.identity {
                        return Err(Error::Invalid);
                    }
                    self.tracker.track_current(&job)?;
                    observation.jobs.insert(admission.identity, Ok(job));
                    Ok(())
                })
                .is_ok();
            events.extend(
                admission
                    .requests
                    .into_iter()
                    .map(|request| Event::Registration {
                        request,
                        registered,
                    }),
            );
        }
        for (identity, job) in observation.jobs {
            // A result may describe work retired since it was requested.
            if !self.tracker.contains(&identity) {
                continue;
            }
            if let Ok(job) = &job {
                if JobIdentity::from(job) == identity && !job.name.is_empty() {
                    self.names.insert(identity.clone(), job.name.clone());
                }
            }
            let printer = observation.printers.get(&identity.destination);
            let queue_error = printer.and_then(|result| result.as_ref().err()).cloned();
            let update = self.tracker.observe_with_printer(
                &identity,
                job,
                printer.and_then(|result| result.as_ref().ok()),
            );
            match update {
                Ok(update) => {
                    // Exact terminal accounting remains reachable even while
                    // a queue read fails; failure attention precedes retirement.
                    if let Some(attention) = update.attention {
                        events.push(Event::Attention(attention));
                    }
                    if let Some(reason) = update.retired {
                        self.unavailable.remove(&identity);
                        self.names.remove(&identity);
                        events.push(Event::Retired { identity, reason });
                    } else if let Some(error) = queue_error {
                        self.unavailable(&identity, error, &mut events);
                    } else if self.unavailable.remove(&identity) {
                        events.push(Event::ProviderRecovered { identity });
                    }
                }
                Err(error) => self.unavailable(&identity, error, &mut events),
            }
        }
        events
    }

    pub fn known_name(&self, identity: &JobIdentity) -> &str {
        self.names.get(identity).map_or("", String::as_str)
    }

    fn unavailable(&mut self, identity: &JobIdentity, error: Error, events: &mut Vec<Event>) {
        if self.unavailable.insert(identity.clone()) {
            events.push(Event::ProviderUnavailable {
                identity: identity.clone(),
                error,
            });
        }
    }
}

trait Provider {
    fn printer(&self, destination: &str) -> Result<Printer, Error>;
    fn job(&self, identity: &JobIdentity) -> Result<Job, Error>;
}
impl Provider for Client {
    fn printer(&self, destination: &str) -> Result<Printer, Error> {
        Client::printer(self, destination)
    }
    fn job(&self, identity: &JobIdentity) -> Result<Job, Error> {
        Client::job(self, &identity.destination, identity.id)
    }
}

fn sample(provider: &impl Provider, identities: Vec<JobIdentity>) -> Observation {
    let mut observation = Observation::default();
    for identity in identities {
        observation
            .printers
            .entry(identity.destination.clone())
            .or_insert_with(|| provider.printer(&identity.destination));
        // Client::job verifies the scheduler ID, destination and account owner.
        observation
            .jobs
            .entry(identity.clone())
            .or_insert_with(|| provider.job(&identity));
    }
    observation
}

#[derive(Debug, PartialEq, Eq)]
enum Work {
    Sample(Vec<JobIdentity>),
    Verify(Vec<JobIdentity>),
}

struct Monitor {
    orders: SyncSender<Work>,
    answers: Receiver<Observation>,
    in_flight: bool,
    // These waiters are owned by already admitted finite relay requests,
    // whose existing broker limit bounds this metadata. They are never durable
    // print identities. Cancellation removes a waiter; duplicate IDs share I/O.
    admissions: BTreeMap<JobIdentity, BTreeSet<u64>>,
    verifying: BTreeSet<JobIdentity>,
    cursor: Option<JobIdentity>,
    more: bool,
    prefer_verification: bool,
    next: Option<Instant>,
    backoff: Duration,
}
impl Monitor {
    fn start(user: &str) -> std::io::Result<Self> {
        let (orders, requests) = mpsc::sync_channel(1);
        let (results, answers) = mpsc::sync_channel(1);
        let client = Client::local_for_user(user);
        std::thread::Builder::new()
            .name("seeddesk-print-attention".into())
            .spawn(move || {
                while let Ok(work) = requests.recv() {
                    let observation = match work {
                        Work::Sample(identities) => sample(&client, identities),
                        Work::Verify(identities) => Observation {
                            admissions: identities
                                .into_iter()
                                .map(|identity| {
                                    let result = client.job(&identity.destination, identity.id);
                                    Admission {
                                        requests: Vec::new(),
                                        identity,
                                        result,
                                    }
                                })
                                .collect(),
                            ..Observation::default()
                        },
                    };
                    if results.send(observation).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            orders,
            answers,
            in_flight: false,
            admissions: BTreeMap::new(),
            verifying: BTreeSet::new(),
            cursor: None,
            more: false,
            prefer_verification: true,
            next: None,
            backoff: SAMPLE,
        })
    }

    fn verify(&mut self, request: u64, identity: JobIdentity) {
        self.admissions.entry(identity).or_default().insert(request);
    }

    fn request_closed(&mut self, request: u64) {
        self.admissions.retain(|identity, requests| {
            requests.remove(&request);
            !requests.is_empty() || self.verifying.contains(identity)
        });
    }

    fn has_admissions(&self) -> bool {
        !self.admissions.is_empty() || !self.verifying.is_empty()
    }

    fn poll(&mut self, now: Instant, ledger: &Ledger) -> Result<Option<Observation>, ()> {
        match self.answers.try_recv() {
            Ok(mut observation) => {
                if !observation.admissions.is_empty() {
                    for admission in &mut observation.admissions {
                        self.verifying.remove(&admission.identity);
                        admission.requests = self
                            .admissions
                            .remove(&admission.identity)
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                    }
                } else {
                    self.in_flight = false;
                    let outage = observation
                        .jobs
                        .values()
                        .any(|result| matches!(result, Err(error) if *error != Error::Gone))
                        || observation.printers.values().any(Result::is_err);
                    self.backoff = if outage {
                        (self.backoff * 2).min(MAX_BACKOFF)
                    } else {
                        SAMPLE
                    };
                    // Finish a healthy sweep in finite batches before waiting
                    // for its next sample. Outages back off even mid-sweep.
                    self.next = Some(
                        now + if self.more && !outage {
                            Duration::ZERO
                        } else {
                            self.backoff
                        },
                    );
                }
                return Ok(Some(observation));
            }
            Err(TryRecvError::Disconnected) => return Err(()),
            Err(TryRecvError::Empty) => {}
        }
        let verification_due = self.verifying.is_empty() && !self.admissions.is_empty();
        let sample_due =
            !self.in_flight && !ledger.is_idle() && self.next.is_none_or(|next| now >= next);
        // Alternate when both are due. Fast validation replies and continuing
        // arrivals cannot starve status reads; a long status sweep cannot keep
        // an accepted native job waiting behind every later polling page.
        if verification_due && (!sample_due || self.prefer_verification) {
            let identities: Vec<_> = self.admissions.keys().take(POLL_BATCH).cloned().collect();
            match self.orders.try_send(Work::Verify(identities.clone())) {
                Ok(()) => {
                    self.verifying.extend(identities);
                    self.prefer_verification = false;
                }
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => return Err(()),
            }
            return Ok(None);
        }
        if ledger.is_idle() {
            self.next = None;
            self.cursor = None;
            self.backoff = SAMPLE;
        } else if sample_due {
            let mut identities: Vec<_> = ledger
                .tracker
                .pending_after(self.cursor.as_ref())
                .take(POLL_BATCH + 1)
                .cloned()
                .collect();
            if identities.is_empty() {
                self.cursor = None;
                identities = ledger
                    .tracker
                    .pending_after(None)
                    .take(POLL_BATCH + 1)
                    .cloned()
                    .collect();
            }
            let more = identities.len() > POLL_BATCH;
            if more {
                identities.pop();
            }
            let cursor = more.then(|| identities.last().expect("nonempty batch").clone());
            match self.orders.try_send(Work::Sample(identities)) {
                Ok(()) => {
                    self.cursor = cursor;
                    self.more = more;
                    self.in_flight = true;
                    self.prefer_verification = true;
                }
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => return Err(()),
            }
        }
        Ok(None)
    }

    fn wake_after(&self, now: Instant, ledger: &Ledger) -> Option<Duration> {
        if self.in_flight || self.has_admissions() {
            Some(IN_FLIGHT_WAKE)
        } else if ledger.is_idle() {
            None
        } else {
            Some(
                self.next
                    .map_or(Duration::ZERO, |next| next.saturating_duration_since(now)),
            )
        }
    }
}

#[derive(Default)]
struct Host {
    enabled: bool,
    user: String,
    monitor: Option<Monitor>,
    retry: Option<Instant>,
}
thread_local! { static HOST: RefCell<Host> = RefCell::new(Host::default()); }

/// No provider I/O or worker is started during the desktop handshake.
pub fn start(_user: &str) {
    #[cfg(not(test))]
    HOST.with(|slot| {
        let mut host = slot.borrow_mut();
        host.user = _user.to_owned();
        host.enabled = true;
    });
}

/// Start at most one batch; return only completed observations. Ordinary
/// generation tests never query their host's printing service.
pub fn poll(now: Instant, ledger: &Ledger) -> Option<Observation> {
    HOST.with(|slot| {
        let host = &mut *slot.borrow_mut();
        if !host.enabled || (ledger.is_idle() && host.monitor.is_none()) {
            return None;
        }
        if host.retry.is_some_and(|retry| now < retry) {
            return None;
        }
        if host.monitor.is_none() {
            match Monitor::start(&host.user) {
                Ok(monitor) => host.monitor = Some(monitor),
                Err(_) => return Some(worker_unavailable(host, now, ledger)),
            }
        }
        match host
            .monitor
            .as_mut()
            .expect("started monitor")
            .poll(now, ledger)
        {
            Ok(observation) => observation,
            Err(()) => Some(worker_unavailable(host, now, ledger)),
        }
    })
}

fn worker_unavailable(host: &mut Host, now: Instant, ledger: &Ledger) -> Observation {
    let admissions = host
        .monitor
        .take()
        .map(|monitor| {
            monitor
                .admissions
                .into_iter()
                .map(|(identity, requests)| Admission {
                    requests: requests.into_iter().collect(),
                    identity,
                    result: Err(Error::Unavailable),
                })
                .collect()
        })
        .unwrap_or_default();
    host.retry = Some(now + MAX_BACKOFF);
    Observation {
        admissions,
        jobs: ledger
            .tracker
            .pending()
            .take(POLL_BATCH)
            .cloned()
            .map(|identity| (identity, Err(Error::Unavailable)))
            .collect(),
        printers: BTreeMap::new(),
    }
}

pub fn wake_after(now: Instant, ledger: &Ledger) -> Option<Duration> {
    HOST.with(|slot| {
        let host = slot.borrow();
        if !host.enabled
            || (ledger.is_idle()
                && host
                    .monitor
                    .as_ref()
                    .is_none_or(|monitor| !monitor.in_flight && !monitor.has_admissions()))
        {
            return None;
        }
        if let Some(retry) = host.retry.filter(|retry| *retry > now) {
            return Some(retry.saturating_duration_since(now));
        }
        host.monitor
            .as_ref()
            .map_or((!ledger.is_idle()).then_some(Duration::ZERO), |monitor| {
                monitor.wake_after(now, ledger)
            })
    })
}

/// Queued metadata follows live relay calls. A completed verification may
/// still follow a real accepted job after its requester has gone away.
pub fn request_closed(request: u64) {
    HOST.with(|slot| {
        if let Some(monitor) = slot.borrow_mut().monitor.as_mut() {
            monitor.request_closed(request);
        }
    });
}

pub fn registration_reply(registered: bool) -> Vec<u8> {
    if registered {
        br#"{"registered":true}"#.to_vec()
    } else {
        br#"{"registered":false,"error":"The print job could not be followed. It may already have been accepted; check Printers in Settings before printing again."}"#.to_vec()
    }
}

/// The relay authenticates the application, not its scheduler ID. Verify a
/// candidate on the existing worker before admitting it or confirming tracking.
/// None leaves this service request awaiting its finite worker answer.
pub fn registration(
    ledger: &Ledger,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        service: String,
        version: u32,
        operation: String,
        destination: String,
        id: u32,
    }
    let call = (!descriptor)
        .then(|| serde_json::from_slice::<Request>(body).ok())
        .flatten()
        .filter(|call| {
            call.service == "printing_attention"
                && call.version == 1
                && call.operation == "register"
                && seeddesk_printing::valid_name(&call.destination)
                && call.id > 0
                && call.id <= i32::MAX as u32
        });
    let Some(call) = call else {
        return Some(registration_reply(false));
    };
    let identity = JobIdentity {
        destination: call.destination,
        id: call.id,
    };
    if ledger.tracker.contains(&identity) {
        return Some(registration_reply(true));
    }
    let queued = HOST.with(|slot| {
        let host = &mut *slot.borrow_mut();
        if !host.enabled
            || host
                .retry
                .is_some_and(|retry| seeddesk_core::clock::behaviour() < retry)
        {
            return false;
        }
        if host.monitor.is_none() {
            match Monitor::start(&host.user) {
                Ok(monitor) => host.monitor = Some(monitor),
                Err(_) => return false,
            }
        }
        host.monitor
            .as_mut()
            .expect("started monitor")
            .verify(request, identity);
        true
    });
    (!queued).then(|| registration_reply(false))
}

#[cfg(test)]
mod tests;
