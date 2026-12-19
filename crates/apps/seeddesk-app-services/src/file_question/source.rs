//! A cached application-owned place, updated by its existing reader.
use super::Place;
use std::sync::{Arc, Mutex, PoisonError};

/// Generated source status has its own protocol sanity bound. Keep whole
/// reasons and report how many did not fit, rather than cutting a sentence.
pub const MAX_PLACE_STATUS_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceUpdate {
    pub place: Place,
    pub status: Option<String>,
    pub retry: bool,
    pub busy: bool,
    pub revision: u64,
}

struct State {
    update: PlaceUpdate,
    destination: Option<(String, usize)>,
    ready: bool,
    shown: Place,
    delivery_failure: Option<DeliveryFailure>,
    generation: u64,
}

#[derive(serde::Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Acknowledgement {
    Accepted { version: u32 },
    Unavailable { version: u32, reason: String },
}

/// Clones share one owner; asking again requests a refresh, never another reader.
#[derive(Clone)]
pub struct PlaceSource {
    state: Arc<Mutex<State>>,
    delivery: Arc<Mutex<()>>,
    refresh: Arc<dyn Fn() + Send + Sync>,
    lease: Option<Arc<dyn Send + Sync>>,
}

impl std::fmt::Debug for PlaceSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PlaceSource")
            .field("update", &self.cached())
            .finish_non_exhaustive()
    }
}

impl PlaceSource {
    /// refresh must only queue work (no storage or service calls), as a window thread may invoke
    /// it.
    pub fn new(initial: PlaceUpdate, refresh: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                shown: initial.place.clone(),
                update: initial,
                destination: None,
                ready: false,
                delivery_failure: None,
                generation: 0,
            })),
            delivery: Arc::new(Mutex::new(())),
            refresh: Arc::new(refresh),
            lease: None,
        }
    }
    pub fn keeping(mut self, lease: Arc<dyn Send + Sync>) -> Self {
        self.lease = Some(lease);
        self
    }
    /// Only a short memory lock; this never reads storage or contacts the desktop.
    pub fn cached(&self) -> PlaceUpdate {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Self::observation(&state)
    }
    pub fn refresh(&self) {
        (self.refresh)();
    }
    pub fn cache(&self, update: PlaceUpdate) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if update.revision >= state.update.revision {
            state.update = update;
            state.delivery_failure = None;
            state.generation = state.generation.wrapping_add(1);
        }
    }
    /// Completed rows (busy == false) win over a late Checking (busy == true) update of the same
    /// revision.
    pub fn cache_publication(&self, update: PlaceUpdate) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if update.revision < state.update.revision
            || update.revision == state.update.revision && update.busy && !state.update.busy
        {
            return false;
        }
        state.update = update;
        state.delivery_failure = None;
        state.generation = state.generation.wrapping_add(1);
        true
    }
    /// Reproject only owned presentation under a short memory lock. The caller
    /// keeps rows/revisions intact; a delivery failure retains its typed provenance.
    pub fn reword_cached(&self, words: impl FnOnce(&mut PlaceUpdate, &mut Place)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let State { update, shown, .. } = &mut *state;
        words(update, shown);
        let previous = state.update.status.clone();
        if let Some(failure) = &mut state.delivery_failure {
            if failure.previous.is_some() {
                failure.previous = previous;
            }
        }
        state.generation = state.generation.wrapping_add(1);
    }
    /// Call on an existing reader/question worker, never a window. This publishes
    /// the latest cache and cannot install a late snapshot in a previous language.
    pub fn publish_cached(&self) {
        self.publish_cached_with(crate::desktop_service::call);
    }
    pub fn publish_cached_with(&self, mut call: impl FnMut(&[u8]) -> Result<Vec<u8>, String>) {
        let destination = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.ready.then(|| state.destination.clone()).flatten()
        };
        if let Some((key, place)) = destination {
            self.deliver_cached(&key, place, false, &mut call);
        }
    }
    /// Call on the owning reader, never a window thread. Older observations
    /// cannot replace a newer snapshot or publish to a retired question.
    pub fn publish(&self, update: PlaceUpdate) {
        self.publish_with(update, crate::desktop_service::call);
    }
    fn publish_with(
        &self,
        update: PlaceUpdate,
        call: impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
    ) {
        if self.cache_publication(update) {
            self.publish_cached_with(call);
        }
    }
    pub(super) fn attach(&self, key: &str, place: usize) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.destination = Some((key.to_owned(), place));
        // Key is not yet registered with desktop; readers cannot deliver until Ready arrives.
        state.ready = false;
        state.delivery_failure = None;
        state.generation = state.generation.wrapping_add(1);
    }
    pub(super) fn bind(&self, key: &str, place: usize) {
        self.bind_with(key, place, crate::desktop_service::call);
    }
    fn bind_with(
        &self,
        key: &str,
        place: usize,
        mut call: impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
    ) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state
                .destination
                .as_ref()
                .is_some_and(|(bound, index)| bound == key && *index == place)
            {
                return;
            }
            state.ready = true;
            // Ready also reconciles: clear delivery_failure and resend the full current value.
            state.delivery_failure = None;
            state.generation = state.generation.wrapping_add(1);
        }
        self.deliver_cached(key, place, true, &mut call);
    }
    fn deliver_cached(
        &self,
        key: &str,
        place: usize,
        full: bool,
        mut call: impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
    ) {
        // Only worker threads lock delivery (windows only take state); read state after acquiring
        // delivery so a queued Checking call cannot overtake a completed result.
        let _delivery = self.delivery.lock().unwrap_or_else(PoisonError::into_inner);
        let (update, status_only, generation) = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.ready
                || !state
                    .destination
                    .as_ref()
                    .is_some_and(|(bound, index)| bound == key && *index == place)
            {
                return;
            }
            (
                Self::observation(&state),
                !full && (state.delivery_failure.is_some() || state.update.busy),
                state.generation,
            )
        };
        self.deliver(key, place, &update, status_only, generation, &mut call);
    }
    pub(super) fn unbind(&self, key: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .destination
            .as_ref()
            .is_some_and(|(bound, _)| bound == key)
        {
            state.destination = None;
            state.ready = false;
            state.generation = state.generation.wrapping_add(1);
        }
    }
    fn observation(state: &State) -> PlaceUpdate {
        let mut update = state.update.clone();
        if let Some(reason) = &state.delivery_failure {
            update.place = state.shown.clone();
            let preferences = crate::regional::preferences();
            update.status = Some(crate::regional::with_preferences(&preferences, || {
                reason.render()
            }));
            update.retry = true;
            update.busy = false;
        }
        update
    }
    fn deliver(
        &self,
        key: &str,
        index: usize,
        update: &PlaceUpdate,
        status_only: bool,
        generation: u64,
        call: &mut impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
    ) {
        let result = Self::send(key, index, update, status_only, call);
        let failed = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state
                .destination
                .as_ref()
                .is_none_or(|(bound, place)| bound != key || *place != index)
                || state.generation != generation
            {
                return;
            }
            match result {
                Ok(()) => {
                    if !status_only {
                        state.shown = update.place.clone();
                        state.delivery_failure = None;
                    }
                    None
                }
                Err(reason) => {
                    let already_failed = state.delivery_failure.is_some();
                    if let Some(failure) = &mut state.delivery_failure {
                        failure.notice = Some(reason);
                    } else {
                        state.delivery_failure = Some(DeliveryFailure {
                            previous: update.status.clone().filter(|_| !update.busy),
                            update: reason,
                            notice: None,
                        });
                    }
                    state.generation = state.generation.wrapping_add(1);
                    Some((Self::observation(&state), state.generation, already_failed))
                }
            }
        };
        if let Some((failed, generation, false)) = failed {
            // The existing worker reconciles status; no storage read or row replacement.
            if let Err(reason) = Self::send(key, index, &failed, true, call) {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if state
                    .destination
                    .as_ref()
                    .is_some_and(|(bound, place)| bound == key && *place == index)
                    && state.generation == generation
                {
                    if let Some(failure) = &mut state.delivery_failure {
                        failure.notice = Some(reason);
                    }
                    state.generation = state.generation.wrapping_add(1);
                }
            }
        }
    }
    fn send(
        key: &str,
        index: usize,
        update: &PlaceUpdate,
        status_only: bool,
        call: &mut impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
    ) -> Result<(), SendFailure> {
        let mut body = serde_json::json!({
            "service": super::SERVICE, "version": super::VERSION,
            "place_update": { "key": key, "place": index,
                "revision": update.revision, "status": update.status,
                "retry": update.retry, "busy": update.busy
            }
        });
        if !status_only {
            body["place_update"]["value"] = serde_json::json!({
                "label": update.place.label, "when_empty": update.place.when_empty,
                "items": update.place.items.iter().map(|item| serde_json::json!({"id":item.id,"label":item.label,"detail":item.detail})).collect::<Vec<_>>()
            });
        }
        let body =
            serde_json::to_vec(&body).map_err(|error| SendFailure::Prepare(error.to_string()))?;
        let answer = call(&body).map_err(SendFailure::External)?;
        let reply: Acknowledgement = serde_json::from_slice(&answer)
            .map_err(|error| SendFailure::Read(error.to_string()))?;
        match reply {
            Acknowledgement::Accepted {
                version: super::VERSION,
            } => Ok(()),
            Acknowledgement::Unavailable {
                version: super::VERSION,
                reason,
            } => Err(SendFailure::External(reason)),
            _ => Err(SendFailure::DifferentVersion),
        }
    }
}

#[derive(Clone, Debug)]
enum SendFailure {
    External(String),
    Prepare(String),
    Read(String),
    DifferentVersion,
}
impl SendFailure {
    fn render(&self) -> String {
        match self {
            Self::External(detail) => detail.clone(),
            Self::Prepare(detail) => {
                crate::localization::with_detail("place.prepare.failed", detail)
            }
            Self::Read(detail) => crate::localization::with_detail("place.reply.failed", detail),
            Self::DifferentVersion => crate::localization::text("place.version.failed").into(),
        }
    }
}
#[derive(Clone, Debug)]
struct DeliveryFailure {
    previous: Option<String>,
    update: SendFailure,
    notice: Option<SendFailure>,
}
impl DeliveryFailure {
    fn render(&self) -> String {
        let mut reasons = Vec::new();
        if let Some(previous) = &self.previous {
            reasons.push(previous.clone());
        }
        reasons.push(self.update.render());
        if let Some(notice) = &self.notice {
            reasons.push(crate::localization::with_detail(
                "place.notice.failed",
                &notice.render(),
            ));
        }
        let mut status =
            crate::localization::plural("place.delivery.failed", reasons.len() as u64, &[]);
        let mut omitted = reasons.len();
        for reason in reasons {
            let shown: String = reason
                .chars()
                .flat_map(|character| {
                    if character.is_control() && !matches!(character, '\n' | '\t') {
                        character.escape_default().collect::<Vec<_>>()
                    } else {
                        vec![character]
                    }
                })
                .collect();
            let suffix = format!(
                "\n{}",
                crate::localization::plural(
                    "recent.omitted",
                    omitted.saturating_sub(1) as u64,
                    &[]
                )
            );
            if status.len() + 1 + shown.len() + suffix.len() <= MAX_PLACE_STATUS_BYTES {
                status.push('\n');
                status.push_str(&shown);
                omitted -= 1;
            }
        }
        if omitted != 0 {
            status.push('\n');
            status.push_str(&crate::localization::plural(
                "recent.omitted",
                omitted as u64,
                &[],
            ));
        }
        status
    }
}
#[cfg(test)]
fn delivery_failure_details(previous: Option<&str>, reason: &str) -> String {
    DeliveryFailure {
        previous: previous.map(str::to_owned),
        update: SendFailure::External(reason.into()),
        notice: None,
    }
    .render()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn initial() -> PlaceUpdate {
        PlaceUpdate {
            place: Place {
                label: "Recent".into(),
                when_empty: "Checking".into(),
                items: Vec::new(),
            },
            status: None,
            retry: false,
            busy: true,
            revision: 1,
        }
    }
    fn accepted() -> Result<Vec<u8>, String> {
        Ok(br#"{"result":"accepted","version":1}"#.to_vec())
    }

    #[test]
    fn completion_between_attach_and_ready_is_cached_without_a_delivery_failure() {
        let source = PlaceSource::new(initial(), || {});
        source.attach("question", 0);
        let mut completed = initial();
        completed.busy = false;
        completed.revision = 2;
        completed.place.items.push(super::super::Item {
            id: "/fresh".into(),
            label: "Fresh".into(),
            detail: String::new(),
        });
        source.publish_with(completed.clone(), |_| {
            panic!("the desktop has not registered this key")
        });
        assert_eq!(source.cached(), completed);
        assert!(source.state.lock().unwrap().delivery_failure.is_none());
        assert!(!source.state.lock().unwrap().ready);
        let mut requests = Vec::new();
        source.bind_with("question", 0, |body| {
            requests.push(serde_json::from_slice::<serde_json::Value>(body).unwrap());
            accepted()
        });
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0]["place_update"]["value"]["items"][0]["id"],
            "/fresh"
        );
        assert_eq!(requests[0]["place_update"]["busy"], false);
        assert!(source.state.lock().unwrap().ready);
        assert_eq!(source.cached(), completed);
    }

    #[test]
    fn refused_update_keeps_admitted_rows_and_sends_only_failure_status() {
        let source = PlaceSource::new(initial(), || {
            panic!("reconciliation must not refresh storage")
        });
        source.attach("question", 0);
        source.bind_with("question", 0, |_| accepted());
        let mut update = initial();
        update.revision = 2;
        update.busy = false;
        update.place.items.push(super::super::Item {
            id: "x".repeat(257),
            label: "Long path".into(),
            detail: String::new(),
        });
        let mut requests = Vec::new();
        source.publish_with(update, |body| {
            requests.push(serde_json::from_slice::<serde_json::Value>(body).unwrap());
            if requests.len() == 1 {
                Ok(br#"{"result":"unavailable","version":1,"reason":"The place exceeds its recorded bound."}"#.to_vec())
            } else { accepted() }
        });
        assert_eq!(requests.len(), 2);
        assert!(requests[0]["place_update"]["value"].is_object());
        assert!(requests[1]["place_update"].get("value").is_none());
        assert_eq!(requests[1]["place_update"]["busy"], false);
        assert_eq!(requests[1]["place_update"]["retry"], true);
        assert!(requests[1]["place_update"]["status"]
            .as_str()
            .unwrap()
            .contains("recorded bound"));
        let cached = source.cached();
        assert_eq!(cached.place, initial().place);
        assert!(!cached.busy && cached.retry);
        source.bind_with("question", 0, |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert!(request["place_update"]["value"].is_object());
            accepted()
        });
    }

    #[test]
    fn lost_update_and_notice_replies_are_reconciled_from_cache_without_a_second_reader() {
        let source = PlaceSource::new(initial(), || {
            panic!("Ready only resends a cached observation")
        });
        source.attach("question", 0);
        source.bind_with("question", 0, |_| accepted());
        let mut update = initial();
        update.revision = 2;
        update.busy = false;
        update.place.when_empty = "Nothing opened yet".into();
        let mut calls = 0;
        source.publish_with(update.clone(), |_| {
            calls += 1;
            Err(if calls == 1 {
                "The update reply was lost."
            } else {
                "The notice reply was lost."
            }
            .into())
        });
        assert_eq!(calls, 2);
        assert!(!source.cached().busy && source.cached().retry);
        assert!(source
            .cached()
            .status
            .unwrap()
            .contains("The update reply was lost."));
        source.bind_with("question", 0, |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert!(request["place_update"]["value"].is_object());
            assert_eq!(request["place_update"]["revision"], 2);
            accepted()
        });
        update.revision = 3;
        source.publish_with(update.clone(), |_| accepted());
        assert_eq!(source.cached(), update);
    }

    #[test]
    fn an_old_delivery_failure_cannot_annotate_a_new_question_or_revision() {
        let source = PlaceSource::new(initial(), || {});
        source.attach("old", 0);
        source.bind_with("old", 0, |_| accepted());
        let mut next = initial();
        next.revision = 2;
        source.publish_with(initial(), |_| {
            source.attach("new", 1);
            source.cache(next.clone());
            Err("old reply lost".into())
        });
        assert_eq!(source.cached(), next);
        assert_eq!(
            source.state.lock().unwrap().destination,
            Some(("new".into(), 1))
        );
    }

    #[test]
    fn a_delivery_explanation_never_breaks_the_status_boundary() {
        assert!(delivery_failure_details(None, "bad\u{1b}reply").contains("bad\\u{1b}reply"));
        let status =
            delivery_failure_details(None, &"A whole sentence. ".repeat(MAX_PLACE_STATUS_BYTES));
        assert!(status.len() <= MAX_PLACE_STATUS_BYTES);
        assert!(status.ends_with("and 1 more."));
        let history = "The cached history could not be read.";
        let status = delivery_failure_details(Some(history), "The update reply was lost.");
        assert!(status.contains(history));
        assert!(status.contains("The update reply was lost."));
        let oversized = "A whole history explanation. ".repeat(MAX_PLACE_STATUS_BYTES);
        let status = delivery_failure_details(Some(&oversized), "The update reply was lost.");
        assert!(status.contains("The update reply was lost."));
        assert!(status.ends_with("and 1 more."));
    }

    #[test]
    fn checking_cannot_replace_a_completed_observation_of_the_same_revision() {
        let source = PlaceSource::new(initial(), || {});
        let checking = initial();
        let mut completed = checking.clone();
        completed.busy = false;
        completed.status = Some("The current list".into());
        source.publish_with(completed.clone(), |_| {
            panic!("unbound source uses only memory")
        });
        source.attach("question", 0);
        source.publish_with(checking, |_| {
            panic!("the queued Checking snapshot is superseded")
        });
        assert_eq!(source.cached(), completed);
        source.bind_with("question", 0, |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(request["place_update"]["busy"], false);
            assert_eq!(request["place_update"]["status"], "The current list");
            accepted()
        });
    }

    #[test]
    fn a_lost_checking_reply_also_sends_a_failure_without_replacing_rows() {
        let source = PlaceSource::new(initial(), || {});
        source.attach("question", 0);
        let mut requests = Vec::new();
        source.bind_with("question", 0, |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(
                request["place_update"].get("value").is_some(),
                requests.is_empty()
            );
            requests.push(request);
            if requests.len() == 1 {
                Err("The Checking reply was lost.".into())
            } else {
                accepted()
            }
        });
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["place_update"]["busy"], true);
        assert_eq!(requests[1]["place_update"]["busy"], false);
        assert_eq!(requests[1]["place_update"]["retry"], true);
        assert!(requests[1]["place_update"]["status"]
            .as_str()
            .unwrap()
            .contains("The Checking reply was lost."));
    }

    #[test]
    fn a_checking_call_failure_cannot_replace_a_completed_result_while_it_is_away() {
        let source = PlaceSource::new(initial(), || {});
        source.attach("question", 0);
        let mut completed = initial();
        completed.busy = false;
        completed.status = Some("The current list".into());
        source.bind_with("question", 0, |_| {
            source.cache(completed.clone());
            Err("the old Checking reply was lost".into())
        });
        assert_eq!(source.cached(), completed);
    }
    #[test]
    fn stale_observations_cannot_replace_the_newest_cached_place() {
        let initial = PlaceUpdate {
            place: Place {
                label: "Recent".into(),
                when_empty: "Checking".into(),
                items: Vec::new(),
            },
            status: None,
            retry: false,
            busy: true,
            revision: 2,
        };
        let source = PlaceSource::new(initial.clone(), || {});
        let mut old = initial.clone();
        old.revision = 1;
        old.busy = false;
        source.publish(old);
        assert_eq!(source.cached(), initial);
        let mut new = initial;
        new.revision = 3;
        new.busy = false;
        source.publish(new.clone());
        assert_eq!(source.clone().cached(), new);
    }

    #[test]
    fn cancelling_an_older_question_cannot_detach_a_newer_one() {
        let source = PlaceSource::new(
            PlaceUpdate {
                place: Place {
                    label: "Recent".into(),
                    when_empty: "Checking".into(),
                    items: Vec::new(),
                },
                status: None,
                retry: false,
                busy: true,
                revision: 1,
            },
            || {},
        );
        source.attach("old", 0);
        source.attach("new", 1);
        source.unbind("old");
        source.bind("old", 0);
        assert_eq!(
            source.state.lock().unwrap().destination,
            Some(("new".into(), 1))
        );
        source.unbind("new");
        assert!(source.state.lock().unwrap().destination.is_none());
    }
    #[test]
    fn late_cached_publication_sends_the_latest_projection_outside_the_state_lock() {
        let source = PlaceSource::new(initial(), || panic!("publication must not refresh storage"));
        source.attach("opaque-key", 2);
        source.bind_with("opaque-key", 2, |_| accepted());
        let mut completed = initial();
        completed.busy = false;
        completed.place.items.push(super::super::Item {
            id: "opaque {name}".into(),
            label: "external Save Grüße".into(),
            detail: "/raw/path".into(),
        });
        assert!(source.cache_publication(completed));
        source.reword_cached(|update, shown| {
            update.place.label = "Zuletzt verwendete Dateien".into();
            update.status = Some("Die Liste wurde aktualisiert.".into());
            shown.label.clone_from(&update.place.label);
        });
        let expected = source.cached();
        let mut calls = 0;
        source.publish_cached_with(|body| {
            assert!(source.state.try_lock().is_ok());
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(request["place_update"]["key"], "opaque-key");
            assert_eq!(request["place_update"]["place"], 2);
            assert_eq!(request["place_update"]["revision"], 1);
            assert_eq!(
                request["place_update"]["value"]["label"],
                "Zuletzt verwendete Dateien"
            );
            assert_eq!(
                request["place_update"]["value"]["items"][0]["id"],
                "opaque {name}"
            );
            calls += 1;
            accepted()
        });
        assert_eq!(calls, 1);
        assert_eq!(source.cached(), expected);
    }
    #[test]
    fn delivery_failures_reword_from_provenance_and_keep_provider_prefixes_opaque() {
        use crate::regional::{self, Language, Preferences};
        let english = Preferences {
            language: Language::English,
            ..Default::default()
        };
        let german = Preferences {
            language: Language::German,
            ..Default::default()
        };
        let source = PlaceSource::new(initial(), || {});
        source.attach("question", 0);
        source.bind_with("question", 0, |_| accepted());
        let raw = "50 unreadable: external Save {name} Grüße";
        let notice = "1 unreadable: The list could not be updated.\nexternal notice {count}";
        let mut completed = initial();
        completed.busy = false;
        completed.status = Some("provider prior status".into());
        let mut calls = 0;
        regional::with_preferences(&english, || {
            source.publish_with(completed, |_| {
                calls += 1;
                Err(if calls == 1 {
                    raw.into()
                } else {
                    notice.into()
                })
            })
        });
        assert_eq!(calls, 2);
        let (update_raw, notice_raw) = {
            let state = source.state.lock().unwrap();
            let failure = state.delivery_failure.as_ref().unwrap();
            let SendFailure::External(update) = &failure.update else {
                panic!("opaque update error");
            };
            let Some(SendFailure::External(notice)) = &failure.notice else {
                panic!("opaque notice error");
            };
            (update.clone(), notice.clone())
        };
        assert_eq!(update_raw, raw);
        assert_eq!(notice_raw, notice);
        regional::with_preferences(&german, || {
            let shown = source.cached().status.unwrap();
            assert!(shown.starts_with("3 Meldungen: Die Liste konnte nicht aktualisiert werden."));
            assert!(shown.contains(raw));
            assert!(shown.contains(notice));
            assert!(shown.contains("Der Desktop hat auch die Meldung nicht bestätigt."));
            assert_eq!(
                shown
                    .matches("Die Liste konnte nicht aktualisiert werden.")
                    .count(),
                1
            );
        });
    }
    #[test]
    fn a_reply_for_a_previous_locale_projection_cannot_annotate_the_current_cache() {
        let source = PlaceSource::new(initial(), || {});
        source.attach("question", 0);
        source.bind_with("question", 0, |_| {
            source.reword_cached(|update, shown| {
                update.place.label = "Deutsch".into();
                shown.label = "Deutsch".into();
            });
            Err("opaque previous-locale failure".into())
        });
        assert_eq!(source.cached().place.label, "Deutsch");
        assert!(source.state.lock().unwrap().delivery_failure.is_none());
    }
}
