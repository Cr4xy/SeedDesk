//! Successful acknowledgements and failure-only pacing for scheduler metadata.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PublicationKind {
    Queue,
    Repair,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PublicationValue {
    Queue(crate::wait_graph::QueueLoan, bool, bool, bool),
    Repair(bool, Option<u32>, bool, bool, bool),
}
impl PublicationValue {
    fn deleting(&self) -> bool {
        match *self {
            Self::Queue(_, _, _, deleting) | Self::Repair(_, _, _, _, deleting) => deleting,
        }
    }
}
struct Failed {
    next: Option<Instant>,
    delay: Duration,
    shown: bool,
}
struct Entry {
    desired: PublicationValue,
    confirmed: Option<PublicationValue>,
    failed: Option<Failed>,
    retired: bool,
}
#[derive(Default)]
pub(super) struct PublicationBook {
    entries: BTreeMap<PublicationKind, BTreeMap<String, Entry>>,
}
impl PublicationBook {
    pub(super) fn confirmed_repairs(&self) -> impl Iterator<Item = (&str, bool)> {
        self.entries
            .get(&PublicationKind::Repair)
            .into_iter()
            .flat_map(|entries| entries.iter())
            .filter_map(|(chat, entry)| match entry.confirmed {
                Some(PublicationValue::Repair(carries, ..)) => Some((chat.as_str(), carries)),
                _ => None,
            })
    }
    /// Borrow identities for the ordinary unchanged UI turn: no vector,
    /// cloned name, or temporary set is needed until something actually changes.
    pub(super) fn unchanged<'a>(
        &self,
        kind: PublicationKind,
        desired: impl IntoIterator<Item = (&'a str, PublicationValue)>,
        now: Instant,
    ) -> bool {
        let mut desired = desired.into_iter();
        let Some(entries) = self.entries.get(&kind) else {
            return desired.next().is_none();
        };
        let mut count = 0;
        for (chat, value) in desired {
            count += 1;
            if !entries.get(chat).is_some_and(|entry| {
                entry.desired == value
                    && (entry.retired
                        || entry.confirmed.as_ref() == Some(&value)
                        || entry
                            .failed
                            .as_ref()
                            .is_some_and(|failure| failure.next.is_none_or(|at| now < at)))
            }) {
                return false;
            }
        }
        count == entries.len()
    }
    pub(super) fn due(
        &mut self,
        kind: PublicationKind,
        desired: Vec<(String, PublicationValue)>,
        now: Instant,
    ) -> Vec<(String, PublicationValue)> {
        let present = desired
            .iter()
            .map(|(chat, _)| chat.as_str())
            .collect::<BTreeSet<_>>();
        let entries = self.entries.entry(kind).or_default();
        entries.retain(|chat, _| present.contains(chat.as_str()));
        desired
            .into_iter()
            .filter(|(chat, value)| {
                let entry = entries.entry(chat.clone()).or_insert_with(|| Entry {
                    desired: value.clone(),
                    confirmed: None,
                    failed: None,
                    retired: false,
                });
                if entry.desired != *value {
                    if entry.failed.take().is_some() {
                        Self::journal(kind, chat, "ended", "desired value changed");
                    }
                    entry.desired = value.clone();
                    entry.retired = false;
                }
                !entry.retired
                    && entry.confirmed.as_ref() != Some(value)
                    && entry
                        .failed
                        .as_ref()
                        .is_none_or(|failure| failure.next.is_some_and(|at| now >= at))
            })
            .collect()
    }
    /// Show a failing stretch once, and again if retries become a permanent refusal.
    pub(super) fn settle(
        &mut self,
        kind: PublicationKind,
        chat: &str,
        attempted: PublicationValue,
        result: Result<()>,
        now: Instant,
        admission: bool,
    ) -> Option<(String, bool)> {
        let entry = self.entries.get_mut(&kind)?.get_mut(chat)?;
        match result {
            Ok(()) => {
                let matches_desired = entry.desired == attempted;
                let retired = attempted.deleting();
                entry.confirmed = Some(attempted);
                entry.retired = retired;
                if matches_desired && entry.failed.take().is_some() {
                    Self::journal(kind, chat, "ended", "written");
                }
                None
            }
            Err(error) if entry.desired == attempted => {
                if attempted.deleting() {
                    entry.retired = true;
                    entry.failed = None;
                    return None;
                }
                let detail = format!("{error:#}");
                let temporary = admission
                    || error
                        .chain()
                        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
                        .is_some_and(|error| {
                            matches!(
                                error.kind(),
                                std::io::ErrorKind::StorageFull
                                    | std::io::ErrorKind::QuotaExceeded
                                    | std::io::ErrorKind::Interrupted
                                    | std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::ResourceBusy
                                    | std::io::ErrorKind::Other
                            )
                        });
                let previous = entry.failed.take();
                if previous.is_none() {
                    Self::journal(kind, chat, "began", &detail);
                }
                let delay = previous.as_ref().map_or(Duration::from_secs(1), |failure| {
                    (failure.delay * 2).min(Duration::from_secs(30))
                });
                let already_shown = previous.as_ref().is_some_and(|failure| failure.shown);
                let became_permanent = !temporary
                    && previous
                        .as_ref()
                        .is_some_and(|failure| failure.next.is_some());
                let show = (!already_shown || became_permanent)
                    && (!temporary || delay == Duration::from_secs(30));
                entry.failed = Some(Failed {
                    next: temporary.then_some(now + delay),
                    delay,
                    shown: show || previous.is_some_and(|failure| failure.shown),
                });
                show.then_some((detail, temporary))
            }
            Err(_) => None,
        }
    }
    fn journal(kind: PublicationKind, chat: &str, phase: &str, detail: &str) {
        let _ = diagnostic_line(format!("mutator_scheduler_publication_failure chat={chat} kind={kind:?} phase={phase} detail={detail:?}\n"));
    }
}
impl Mutator {
    pub(super) fn finish_metadata_publication(
        &mut self,
        kind: PublicationKind,
        results: Vec<(String, PublicationValue, Result<()>)>,
        admission: bool,
    ) {
        for (identity, value, result) in results {
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            if let Some((reason, retrying)) = self.scheduler_publications.settle(
                kind,
                &identity,
                value,
                result,
                seeddesk_core::clock::behaviour(),
                admission,
            ) {
                let reason = if admission {
                    reason
                        .strip_suffix(filesystem::ADMISSION_RETRY_INSTRUCTION)
                        .unwrap_or(&reason)
                } else {
                    &reason
                }
                .trim_end()
                .trim_end_matches('.');
                self.notice = Some(Notice::navigation(
                    if retrying {
                        "notice.queue_place_retry"
                    } else {
                        "notice.queue_place_failed"
                    },
                    &[("title", &self.chats[index].chat.title())],
                    Some(reason.to_owned()),
                ));
                self.frames.invalidate();
            }
        }
    }
}
