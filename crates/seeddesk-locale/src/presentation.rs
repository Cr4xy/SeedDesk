//! Cached personal presentation preferences shared by apps and Mutator; readers do no I/O, and
//! sessions refresh off painters and the event loop via a bounded transport callback.
//! The desktop writes published_path only when preferences change so Session::on_request can
//! re-read only then instead of polling on a timer.
use crate::Preferences;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, LazyLock, RwLock,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

static CURRENT: LazyLock<RwLock<Option<Preferences>>> = LazyLock::new(|| {
    let value = std::env::var_os("SEEDDESK_LOCALE_PREFERENCES");
    RwLock::new(launch_preferences(
        value.as_ref().map(|value| value.as_encoded_bytes()),
    ))
});
/// Seed the process once, without service or filesystem I/O, before controls are made.
pub fn initialize() {
    LazyLock::force(&CURRENT);
}
fn launch_preferences(value: Option<&[u8]>) -> Option<Preferences> {
    let value = value?;
    if value.len() > 4096 {
        return None;
    }
    decode_preferences(value)
}
thread_local! { static OVERRIDE: RefCell<Option<Preferences>> = const { RefCell::new(None) }; }

pub fn preferences() -> Preferences {
    OVERRIDE
        .with(|value| value.borrow().clone())
        .unwrap_or_else(|| {
            CURRENT
                .read()
                .expect("locale preferences")
                .clone()
                .unwrap_or_default()
        })
}

/// The person's forms for Chinese characters, read on every text layout
/// without copying the rest of the preferences.
pub fn chinese_characters() -> crate::ChineseCharacters {
    OVERRIDE
        .with(|value| value.borrow().as_ref().map(|p| p.chinese_characters))
        .unwrap_or_else(|| {
            CURRENT
                .read()
                .expect("locale preferences")
                .as_ref()
                .map(|p| p.chinese_characters)
                .unwrap_or_default()
        })
}

thread_local! {
    static DIRECTION: std::cell::Cell<Option<crate::LayoutDirection>> =
        const { std::cell::Cell::new(None) };
}

/// Which way this thread's interface is laid out: that of the interface
/// language, unless [`with_layout_direction`] says otherwise. Read on every
/// layout without copying the preferences.
pub fn layout_direction() -> crate::LayoutDirection {
    DIRECTION.get().unwrap_or_else(|| {
        OVERRIDE
            .with(|value| value.borrow().as_ref().map(|p| p.language))
            .unwrap_or_else(|| {
                CURRENT
                    .read()
                    .expect("locale preferences")
                    .as_ref()
                    .map(|p| p.language)
                    .unwrap_or_default()
            })
            .layout_direction()
    })
}

/// Overrides this thread's layout direction regardless of language so controls can be built and
/// tested RTL before an RTL language is offered.
/// Nested scopes restore their predecessor even if the body unwinds.
pub fn with_layout_direction<R>(direction: crate::LayoutDirection, body: impl FnOnce() -> R) -> R {
    struct Restore(Option<crate::LayoutDirection>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DIRECTION.set(self.0);
        }
    }
    let _restore = Restore(DIRECTION.replace(Some(direction)));
    body()
}

/// Whether the shell has a personal snapshot, or a test supplies one.
pub fn preferences_available() -> bool {
    OVERRIDE.with(|value| value.borrow().is_some())
        || CURRENT.read().expect("locale preferences").is_some()
}

/// An explicit formatting context, also used by deterministic app tests.
/// Nested contexts restore their predecessor even if the body unwinds.
pub fn with_preferences<R>(preferences: &Preferences, body: impl FnOnce() -> R) -> R {
    struct Restore(Option<Preferences>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERRIDE.with(|value| *value.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(OVERRIDE.with(|value| value.replace(Some(preferences.clone()))));
    body()
}

/// Path below home where the desktop atomically writes Language & Region preferences whenever—and
/// only when—they change.
/// Following this file tells applications when to read preferences again.
pub fn published_path(home: impl AsRef<Path>) -> PathBuf {
    home.as_ref().join(".config/seeddesk/locale.json")
}

/// The document published at [`published_path`]: a version-one locale reply,
/// which [`decode_preferences`] reads.
pub fn published_document(preferences: &Preferences) -> Vec<u8> {
    serde_json::to_vec(&crate::Reply::Preferences {
        version: 1,
        preferences: preferences.clone(),
    })
    .expect("locale preferences serialize")
}

/// Decode a version-one locale reply. Failed or foreign replies supply no update.
pub fn decode_preferences(answer: &[u8]) -> Option<Preferences> {
    match serde_json::from_slice(answer).ok()? {
        crate::Reply::Preferences {
            version: 1,
            preferences,
        } => Some(preferences),
        _ => None,
    }
}

fn apply(value: Option<Preferences>) -> bool {
    let Some(value) = value else {
        return false;
    };
    apply_to(&CURRENT, value)
}
fn apply_to(current: &RwLock<Option<Preferences>>, value: Preferences) -> bool {
    let mut current = current.write().expect("locale preferences");
    if current.as_ref() == Some(&value) {
        return false;
    }
    *current = Some(value);
    true
}

/// How long after one read the next starts on its own: nothing for a session
/// that reads only when asked ([`Session::request`]).
const READ_PERIOD: Duration = Duration::from_secs(2);

struct ReadState<W> {
    /// When the next read starts; nothing until one is asked for.
    next: Option<Instant>,
    period: Option<Duration>,
    worker: Option<W>,
}
impl<W> ReadState<W> {
    fn new(now: Instant, period: Option<Duration>) -> Self {
        Self {
            next: Some(now),
            period,
            worker: None,
        }
    }
    fn wait(&self, now: Instant) -> Option<Duration> {
        if self.worker.is_some() {
            Some(Duration::from_millis(100))
        } else {
            self.next.map(|next| next.saturating_duration_since(now))
        }
    }
    fn poll(
        &mut self,
        now: Instant,
        finished: impl FnOnce(&W) -> bool,
        finish: impl FnOnce(W) -> Option<Preferences>,
        start: impl FnOnce() -> Option<W>,
        apply: impl FnOnce(Option<Preferences>) -> bool,
    ) -> bool {
        let mut changed = false;
        if self.worker.as_ref().is_some_and(finished) {
            changed = apply(finish(
                self.worker.take().expect("finished preference read"),
            ));
            // A read asked for while this one ran stays asked for.
            if let Some(period) = self.period {
                self.next = Some(now + period);
            }
        }
        if self.worker.is_none() && self.next.is_some_and(|next| now >= next) {
            self.worker = start();
            self.next = self.period.map(|period| now + period);
        }
        changed
    }
}
struct ReadWorker {
    handle: JoinHandle<()>,
    answer: mpsc::Receiver<Option<Preferences>>,
    ready: Arc<AtomicBool>,
}

/// Single-worker refresh session: poll starts/finishes reads (2s period or via Session::request)
/// and returns true when this owner observes a changed snapshot (even from another session),
/// requiring UI relayout/redraw; include wait in the event loop.
/// Readers must bound their own transport I/O because drop/shutdown joins an outstanding read and
/// discards its result rather than detaching or cancelling.
pub struct Session {
    state: ReadState<ReadWorker>,
    notify: Option<Arc<dyn Fn() + Send + Sync>>,
    retired: Vec<JoinHandle<()>>,
    reader: Arc<dyn Fn() -> Option<Preferences> + Send + Sync>,
    observed: Option<Preferences>,
}
impl Session {
    pub fn new(
        now: Instant,
        reader: impl Fn() -> Option<Preferences> + Send + Sync + 'static,
    ) -> Self {
        initialize();
        Self {
            state: ReadState::new(now, Some(READ_PERIOD)),
            notify: None,
            retired: Vec::new(),
            reader: Arc::new(reader),
            observed: CURRENT.read().expect("locale preferences").clone(),
        }
    }
    /// A completion-aware session. `notify` is called after a result is
    /// published, and must wake the consumer's loop without blocking.
    pub fn notifying(
        now: Instant,
        reader: impl Fn() -> Option<Preferences> + Send + Sync + 'static,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let mut session = Self::new(now, reader);
        session.notify = Some(notify);
        session
    }
    /// Reads once immediately, then only when Session::request asks (e.g., following
    /// published_path).
    /// notify fires after each result is published and must wake the consumer's loop without
    /// blocking.
    pub fn on_request(
        now: Instant,
        reader: impl Fn() -> Option<Preferences> + Send + Sync + 'static,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let mut session = Self::notifying(now, reader, notify);
        session.state.period = None;
        session
    }
    /// Read again at the next poll, after any read under way.
    pub fn request(&mut self, now: Instant) {
        self.state.next = Some(self.state.next.map_or(now, |next| next.min(now)));
    }
    pub fn wait(&self, now: Instant) -> Duration {
        self.next_wait(now).unwrap_or(Duration::MAX)
    }
    /// How long until the session has something to do on its own; nothing
    /// while it waits to be asked or to be notified.
    pub fn next_wait(&self, now: Instant) -> Option<Duration> {
        if self.notify.is_some() && self.state.worker.is_some() {
            None
        } else {
            self.state.wait(now)
        }
    }
    pub fn poll(&mut self, now: Instant) -> bool {
        let reader = Arc::clone(&self.reader);
        let notify = self.notify.clone();
        // Reap finished threads without blocking the UI thread so retired wakeups never stall or
        // drop the next read.
        let mut retained = Vec::new();
        for worker in self.retired.drain(..) {
            if worker.is_finished() {
                let _ = worker.join();
            } else {
                retained.push(worker);
            }
        }
        self.retired = retained;
        let retired = &mut self.retired;
        self.state.poll(
            now,
            |worker| worker.ready.load(Ordering::Acquire),
            |worker| {
                let answer = worker.answer.try_recv().ok().flatten();
                retired.push(worker.handle);
                answer
            },
            || {
                let (reply, answer) = mpsc::sync_channel(1);
                let ready = Arc::new(AtomicBool::new(false));
                let completed = ready.clone();
                let handle = std::thread::Builder::new()
                    .name("locale-preferences".into())
                    .spawn(move || {
                        // Even an unwinding transport produces an explicit empty
                        // result, so its consumer cannot wait forever on a worker.
                        let value =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reader()))
                                .ok()
                                .flatten();
                        let _ = reply.send(value);
                        completed.store(true, Ordering::Release);
                        if let Some(notify) = notify {
                            notify();
                        }
                    })
                    .ok()?;
                Some(ReadWorker {
                    handle,
                    answer,
                    ready,
                })
            },
            apply,
        );
        observe(
            &mut self.observed,
            CURRENT.read().expect("locale preferences").clone(),
        )
    }
}
// Each owner sees a change even when another session refreshed the same process
// snapshot first (for example a background half before the window shell).
fn observe(previous: &mut Option<Preferences>, current: Option<Preferences>) -> bool {
    if *previous == current {
        return false;
    }
    *previous = current;
    true
}
impl Drop for Session {
    fn drop(&mut self) {
        for worker in self.retired.drain(..) {
            let _ = worker.join();
        }
        if let Some(worker) = self.state.worker.take() {
            let _ = worker.handle.join();
        }
    }
}

#[cfg(test)]
#[path = "presentation_tests.rs"]
mod tests;
