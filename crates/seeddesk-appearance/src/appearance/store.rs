use super::theme::{Published, Theme, MAX_PUBLISHED_BYTES};
use super::{directory_for_home, Preferences, Snapshot};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_PREFERENCES_BYTES: u64 = 64 * 1024;
pub const REFRESH: Duration = Duration::from_millis(200);

#[derive(Debug)]
pub enum LoadError {
    Retryable(String),
    /// Content this build cannot use; retry after a change or an explicit Retry.
    Permanent(String),
}
impl LoadError {
    pub fn message(self) -> String {
        match self {
            Self::Retryable(message) | Self::Permanent(message) => message,
        }
    }
}
type FileStamp = Option<(u64, u64, i64, i64)>;

/// Observation and delivery have independent state: a temporary read error
/// never makes an unchanged stamp authoritative, and a full queue retains its update.
struct Observation {
    stamp: Option<FileStamp>,
    delivered: Result<Snapshot, String>,
    pending: Option<Result<Snapshot, String>>,
}
impl Observation {
    fn new(snapshot: Snapshot) -> Self {
        Self {
            stamp: None,
            delivered: Ok(snapshot),
            pending: None,
        }
    }
    fn step(
        &mut self,
        stamp: FileStamp,
        load: impl FnOnce() -> Result<Snapshot, LoadError>,
        mut deliver: impl FnMut(Result<Snapshot, String>) -> Result<(), mpsc::TrySendError<()>>,
    ) -> bool {
        if self.stamp.as_ref() != Some(&stamp) {
            let loaded = load();
            self.stamp = (!matches!(loaded, Err(LoadError::Retryable(_)))).then_some(stamp);
            let update = loaded.map_err(LoadError::message);
            self.pending = (!same_observation(&update, &self.delivered)).then_some(update);
        }
        if let Some(update) = self.pending.as_ref() {
            match deliver(update.clone()) {
                Ok(()) => self.delivered = self.pending.take().unwrap(),
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
            }
        }
        true
    }
}

/// Only generation policy calls commit; a single atomic JSON file is authoritative.
#[derive(Clone, Debug)]
pub struct Store {
    pub directory: PathBuf,
    pub daylight: ShownDaylight,
}

/// Shared via Arc<Mutex<...>> so worker saves and reader catalogue updates publish the same desktop
/// daylight step; an unshared store publishes the default day.
#[derive(Clone, Debug, Default)]
pub struct ShownDaylight(Arc<std::sync::Mutex<super::theme::daylight::Step>>);

impl ShownDaylight {
    #[must_use]
    pub fn get(&self) -> super::theme::daylight::Step {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set(&self, step: super::theme::daylight::Step) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = step;
    }
}

impl Store {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            daylight: ShownDaylight::default(),
        }
    }
    #[must_use]
    pub fn showing(mut self, daylight: ShownDaylight) -> Self {
        self.daylight = daylight;
        self
    }
    pub fn for_session() -> Result<Self, String> {
        let home = std::env::var_os("HOME").ok_or("SeedDesk did not provide a home directory.")?;
        Ok(Self::new(directory_for_home(home)))
    }
    pub fn path(&self) -> PathBuf {
        self.directory.join("preferences.json")
    }
    pub fn theme_path(&self) -> PathBuf {
        self.directory.join("theme.json")
    }
    /// Returns None on missing, damaged, foreign, or stale theme.json so the reader falls back to
    /// resolving Theme::chosen itself.
    pub fn published_for(&self, snapshot: &Snapshot) -> Option<Arc<Published>> {
        let file = File::open(self.theme_path()).ok()?;
        let mut bytes = Vec::new();
        file.take(MAX_PUBLISHED_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_PUBLISHED_BYTES {
            return None;
        }
        let published = Published::read(&bytes).ok()?;
        published
            .describes(&snapshot.preferences)
            .then(|| Arc::new(published))
    }
    /// Callers must hold the generation write lock; also called at startup to republish upgraded
    /// themes.
    pub fn publish_theme(&self, preferences: &Preferences) -> Result<Arc<Published>, String> {
        let published = Published::of_at(preferences, self.daylight.get());
        let bytes = published.to_bytes()?;
        if fs::read(self.theme_path()).ok().as_deref() != Some(bytes.as_slice()) {
            self.prepare()?;
            self.write_staged("theme", &self.theme_path(), &bytes)
                .map_err(|error| {
                    format!(
                        "The theme could not be published. Your previous choices remain in use: {error}"
                    )
                })?;
        }
        Ok(Arc::new(published))
    }
    /// Callers must hold the generation write lock; no-op if no preferences file exists.
    pub fn republish_theme(&self) -> Result<(), String> {
        if !self.path().exists() {
            return Ok(());
        }
        let snapshot = self.load()?;
        self.publish_theme(&snapshot.preferences).map(|_| ())
    }
    /// Writes `bytes` to `path` through a complete staged file, synced and
    /// renamed over it: a failed write never truncates what was published.
    fn write_staged(
        &self,
        stem: &str,
        path: &std::path::Path,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        let staged = self
            .directory
            .join(format!(".{stem}-{}.tmp", std::process::id()));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staged)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&staged, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&staged);
        }
        result
    }
    pub fn load(&self) -> Result<Snapshot, String> {
        self.load_classified().map_err(LoadError::message)
    }
    /// Reads the current appearance while preserving Retryable vs Permanent classification; a
    /// missing preferences file returns the default Original snapshot.
    pub fn load_classified(&self) -> Result<Snapshot, LoadError> {
        let file = match File::open(self.path()) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Snapshot::default())
            }
            Err(error) => {
                return Err(LoadError::Retryable(format!(
                    "Appearance preferences could not be opened: {error}"
                )))
            }
        };
        let mut bytes = Vec::new();
        file.take(MAX_PREFERENCES_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                LoadError::Retryable(format!("Appearance preferences could not be read: {error}"))
            })?;
        if bytes.len() as u64 > MAX_PREFERENCES_BYTES {
            return Err(LoadError::Permanent(
                "The appearance preferences file is too large.".into(),
            ));
        }
        let mut snapshot: Snapshot = serde_json::from_slice(&bytes)
            .map_err(|_| "Appearance preferences are damaged. Move preferences.json out of SeedDesk's appearance folder to restore the original appearance, then restart SeedDesk.".to_owned()).map_err(LoadError::Permanent)?;
        snapshot.validate().map_err(LoadError::Permanent)?;
        snapshot.theme = self.published_for(&snapshot);
        Ok(snapshot)
    }
    pub fn prepare(&self) -> Result<(), String> {
        fs::create_dir_all(&self.directory)
            .map_err(|e| format!("The appearance folder could not be created: {e}"))?;
        fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("The appearance folder could not be protected: {e}"))
    }
    /// Caller must serialize mutations; rejects stale revisions.
    pub fn commit(&self, expected: u64, preferences: Preferences) -> Result<Snapshot, String> {
        preferences.validate()?;
        let previous = self.load()?;
        if previous.revision != expected {
            return Err(
                "Appearance changed in another window. Close and reopen Settings before applying these choices."
                    .into(),
            );
        }
        let mut snapshot = Snapshot {
            revision: expected
                .checked_add(1)
                .ok_or("Appearance preferences cannot be updated further.")?,
            preferences,
            ..Snapshot::default()
        };
        self.prepare()?;
        // Publish theme before preferences so readers never see new preferences without a matching
        // theme.
        snapshot.theme = Some(self.publish_theme(&snapshot.preferences)?);
        let bytes = serde_json::to_vec_pretty(&snapshot).map_err(|e| e.to_string())?;
        if let Err(error) = self.write_staged("preferences", &self.path(), &bytes) {
            return Err(format!(
                "The appearance could not be saved. Your previous choices remain in use: {error}"
            ));
        }
        File::open(&self.directory).and_then(|directory| directory.sync_all()).map_err(|error| {
            format!("The new appearance was applied, but its storage could not be confirmed. Reload the choices before trying again: {error}")
        })?;
        Ok(snapshot)
    }
}

fn file_stamp(store: &Store) -> FileStamp {
    let stamp = |path: PathBuf| {
        fs::metadata(path)
            .ok()
            .map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
    };
    // Fold theme.json's stamp into the digest so theme-only republishes trigger a reload.
    let theme = {
        use std::hash::{Hash, Hasher};
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        stamp(store.theme_path()).hash(&mut digest);
        digest.finish()
    };
    stamp(store.path()).map(|(inode, length, seconds, nanoseconds)| {
        (inode, length, seconds, nanoseconds ^ theme as i64)
    })
}

/// Background filesystem observation. Main/UI threads only receive completed
/// snapshots. The owning client joins this worker on drop, including in tests.
pub struct Client {
    updates: mpsc::Receiver<Result<Snapshot, String>>,
    stop: Arc<seeddesk_wait::Flag>,
    consumed: Arc<seeddesk_wait::Wake>,
    worker: Option<JoinHandle<()>>,
    snapshot: Snapshot,
    blocked_until: Option<Instant>,
    layout_changed: bool,
    error: Option<String>,
    store: Store,
    /// Revision adopted by reread(); older or equal updates from the watcher thread are ignored.
    reread: Option<u64>,
}

impl Client {
    pub fn new(store: Store) -> Result<Self, String> {
        Self::notifying(store, Arc::new(|| {}))
    }
    pub fn notifying(store: Store, notify: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        use std::os::fd::AsFd;
        let changes = seeddesk_wait::Paths::new([store.path(), store.theme_path()])
            .map_err(|e| e.to_string())?;
        let snapshot = store.load()?;
        super::adopt(snapshot.clone());
        let reread_store = store.clone();
        let (sender, updates) = mpsc::sync_channel(1);
        let stop = Arc::new(seeddesk_wait::Flag::new().map_err(|e| e.to_string())?);
        let stopped = Arc::clone(&stop);
        let consumed = Arc::new(seeddesk_wait::Wake::new().map_err(|e| e.to_string())?);
        let receipt = Arc::clone(&consumed);
        let initial = snapshot.clone();
        let worker = thread::Builder::new()
            .name("appearance-reader".into())
            .spawn(move || {
                let mut observation = Observation::new(initial);
                let mut changes = Some(changes);
                let mut watch_error = None;
                loop {
                    receipt.clear().ok();
                    if stopped.is_raised() {
                        break;
                    }
                    if changes.is_none() {
                        match seeddesk_wait::Paths::new([store.path(), store.theme_path()]) {
                            Ok(reconnected) => {
                                changes = Some(reconnected);
                                watch_error = None;
                                observation.stamp = None;
                            }
                            Err(error) => {
                                watch_error = Some(format!(
                                    "Appearance updates could not be watched: {error}"
                                ))
                            }
                        }
                    }
                    if !observation.step(
                        file_stamp(&store),
                        || match &watch_error {
                            Some(error) => Err(LoadError::Retryable(error.clone())),
                            None => store.load_classified(),
                        },
                        |update| {
                            sender.try_send(update).map(|()| notify()).map_err(
                                |error| match error {
                                    mpsc::TrySendError::Full(_) => mpsc::TrySendError::Full(()),
                                    mpsc::TrySendError::Disconnected(_) => {
                                        mpsc::TrySendError::Disconnected(())
                                    }
                                },
                            )
                        },
                    ) {
                        break;
                    }
                    // Only a retryable read error owns a retry timer. A full
                    // result slot waits for consumer admission, not a tick.
                    let retry = observation
                        .stamp
                        .is_none()
                        .then(|| seeddesk_wait::Once::after(REFRESH));
                    let bound: &dyn seeddesk_wait::Bound = retry
                        .as_ref()
                        .map_or(&seeddesk_wait::Forever, |retry| retry);
                    struct BoundRef<'a>(&'a dyn seeddesk_wait::Bound);
                    impl seeddesk_wait::Bound for BoundRef<'_> {
                        fn remaining(&self) -> Option<Duration> {
                            self.0.remaining()
                        }
                    }
                    let mut inputs = vec![
                        (stopped.as_fd(), seeddesk_wait::Interest::Readable),
                        (receipt.as_fd(), seeddesk_wait::Interest::Readable),
                    ];
                    if let Some(changes) = &changes {
                        inputs.push((changes.as_fd(), seeddesk_wait::Interest::Readable));
                    }
                    let waited = seeddesk_wait::first_ready(&inputs, &BoundRef(bound));
                    drop(inputs);
                    let observed = waited
                        .and_then(|_| changes.as_mut().map_or(Ok(false), |changes| changes.take()));
                    if let Err(error) = observed {
                        changes = None;
                        watch_error =
                            Some(format!("Appearance updates could not be watched: {error}"));
                        observation.stamp = None;
                        // A broken descriptor owns a bounded reconnect, and
                        // cancellation still wakes this worker immediately.
                        let _ = seeddesk_wait::ready(
                            &*stopped,
                            seeddesk_wait::Interest::Readable,
                            &seeddesk_wait::Once::after(REFRESH),
                        );
                    }
                }
            })
            .map_err(|e| format!("Appearance updates could not be started: {e}"))?;
        Ok(Self {
            updates,
            stop,
            consumed,
            worker: Some(worker),
            snapshot,
            blocked_until: None,
            layout_changed: false,
            error: None,
            store: reread_store,
            reread: None,
        })
    }
    pub fn for_session() -> Result<Self, String> {
        Self::new(Store::for_session()?)
    }
    pub fn for_session_notifying(notify: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        Self::notifying(Store::for_session()?, notify)
    }
    /// Adopt at an event boundary before rebuilding the layout. Returns true
    /// both when a layout changes and when its visible settling period ends.
    pub fn poll(&mut self, now: Instant) -> bool {
        self.adopt(None, now)
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.blocked_until
    }

    /// Synchronously reads the store and adopts it, dropping older queued watcher updates.
    pub fn reread(&mut self, now: Instant) -> bool {
        while self.updates.try_recv().is_ok() {
            let _ = self.consumed.wake();
        }
        let update = self.store.load();
        if let Ok(snapshot) = &update {
            self.reread = Some(snapshot.revision);
        }
        self.adopt(Some(update), now)
    }

    #[cfg(test)]
    fn await_update(&mut self, within: Duration, now: Instant) -> bool {
        match self.updates.recv_timeout(within) {
            Ok(update) => {
                self.adopt(Some(update), now);
                true
            }
            Err(_) => false,
        }
    }

    fn adopt(&mut self, first: Option<Result<Snapshot, String>>, now: Instant) -> bool {
        let mut changed = false;
        self.layout_changed = false;
        let mut next = first.or_else(|| self.updates.try_recv().ok());
        while let Some(update) = next {
            let _ = self.consumed.wake();
            match update {
                Ok(snapshot)
                    if self.error.is_none()
                        && self.reread.is_some_and(|floor| {
                            snapshot.revision < floor || snapshot == self.snapshot
                        }) => {}
                Ok(snapshot) => {
                    let layout_changed = snapshot.preferences.interface_font
                        != self.snapshot.preferences.interface_font
                        || snapshot.preferences.monospace_font
                            != self.snapshot.preferences.monospace_font
                        || snapshot.preferences.text_size != self.snapshot.preferences.text_size
                        || lays_out_differently(&snapshot, &self.snapshot);
                    self.snapshot = snapshot;
                    super::adopt(self.snapshot.clone());
                    self.error = None;
                    self.layout_changed |= layout_changed;
                    if layout_changed {
                        self.blocked_until = Some(now + super::TARGET_SETTLE);
                        super::settle_targets(self.blocked_until);
                    }
                    changed = true;
                }
                Err(error) => {
                    self.error = Some(error);
                    changed = true;
                }
            }
            next = self.updates.try_recv().ok();
        }
        if self.blocked_until.is_some_and(|until| now >= until) {
            self.blocked_until = None;
            super::settle_targets(None);
            changed = true;
        }
        changed
    }
    /// True only when typography changed; color/settling repaints must not trigger relayout (which
    /// cancels drags/resets scroll).
    pub fn layout_changed(&self) -> bool {
        self.layout_changed
    }
    pub fn settling(&self) -> bool {
        self.blocked_until
            .is_some_and(|until| crate::clock::behaviour() < until)
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }
}

/// Checks both snapshot and published theme equality so a theme republished beside unchanged
/// preferences still notifies readers.
fn same_observation(one: &Result<Snapshot, String>, other: &Result<Snapshot, String>) -> bool {
    match (one, other) {
        (Ok(one), Ok(other)) => one == other && one.theme == other.theme,
        (one, other) => one == other,
    }
}

fn lays_out_differently(one: &Snapshot, other: &Snapshot) -> bool {
    if one.preferences.theme == other.preferences.theme && one.theme == other.theme {
        return false;
    }
    let one = Theme::chosen(&one.preferences, one.theme.as_deref());
    let other = Theme::chosen(&other.preferences, other.theme.as_deref());
    one.typography != other.typography || one.spacing != other.spacing || one.shape != other.shape
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop.raise();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{Accent, Background, TextSize};
    struct Fixture(Store);
    impl Fixture {
        fn new() -> Self {
            static FIXTURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let nonce = FIXTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Self(Store::new(
                std::env::temp_dir().join(format!("appearance-{}-{nonce}", std::process::id())),
            ))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.directory);
        }
    }

    #[test]
    fn a_changed_record_notifies_before_its_consumer_polls_and_drop_cancels_the_wait() {
        let fixture = Fixture::new();
        fixture.0.commit(0, Preferences::default()).unwrap();
        let (send, receive) = mpsc::sync_channel(8);
        let mut client = Client::notifying(
            fixture.0.clone(),
            Arc::new(move || {
                let _ = send.try_send(());
            }),
        )
        .unwrap();
        let changed = Preferences {
            text_size: TextSize::LARGEST,
            ..Preferences::default()
        };
        let revision = client.snapshot().revision;
        fixture.0.commit(revision, changed.clone()).unwrap();
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while client.snapshot().preferences != changed {
            receive
                .recv_timeout(
                    seeddesk_test_seal::hang_guard::remaining(guard)
                        .expect("appearance wake never arrived"),
                )
                .unwrap();
            client.poll(crate::clock::behaviour());
        }
        drop(client);
        crate::appearance::adopt(Snapshot::default());
    }

    #[test]
    fn unchanged_stamps_retry_io_errors_and_deliver_equal_good_recovery_once() {
        let good = Snapshot::default();
        let mut observation = Observation::new(good.clone());
        let stamp = Some((1, 20, 3, 4));
        let mut delivered = Vec::new();
        for _ in 0..2 {
            assert!(observation.step(
                stamp,
                || Err(LoadError::Retryable("permission denied".into())),
                |update| {
                    delivered.push(update);
                    Ok(())
                }
            ));
            assert!(observation.stamp.is_none());
        }
        assert_eq!(delivered, [Err("permission denied".into())]);
        observation.step(
            stamp,
            || Ok(good.clone()),
            |update| {
                delivered.push(update);
                Ok(())
            },
        );
        assert_eq!(delivered, [Err("permission denied".into()), Ok(good)]);
        observation.step(
            stamp,
            || panic!("unchanged successful stamp is cached"),
            |_| panic!("no duplicate"),
        );
    }

    #[test]
    fn recovered_snapshot_waits_for_capacity_without_reloading_or_duplicate_delivery() {
        let good = Snapshot::default();
        let stamp = Some((1, 20, 3, 4));
        let mut observation = Observation::new(good.clone());
        let mut recorded = Vec::new();
        observation.step(
            stamp,
            || Err(LoadError::Retryable("offline".into())),
            |update| {
                recorded.push(update);
                Ok(())
            },
        );
        assert_eq!(recorded, [Err("offline".into())]);
        recorded.clear();
        observation.step(
            stamp,
            || Ok(good.clone()),
            |_| Err(mpsc::TrySendError::Full(())),
        );
        assert!(recorded.is_empty());
        observation.step(
            stamp,
            || panic!("successful stamp is cached"),
            |update| {
                recorded.push(update);
                Ok(())
            },
        );
        assert_eq!(recorded, [Ok(good)]);
        observation.step(
            stamp,
            || panic!("no duplicate reload"),
            |_| panic!("no duplicate delivery"),
        );
    }

    #[test]
    fn retryable_error_waiting_for_capacity_is_loaded_again_and_delivered_once() {
        let mut observation = Observation::new(Snapshot::default());
        let stamp = Some((1, 20, 3, 4));
        let loads = std::cell::Cell::new(0);
        let load = || {
            loads.set(loads.get() + 1);
            Err(LoadError::Retryable("offline".into()))
        };
        let mut recorded = Vec::new();
        observation.step(stamp, load, |_| Err(mpsc::TrySendError::Full(())));
        assert!(observation.stamp.is_none());
        assert!(recorded.is_empty());
        observation.step(stamp, load, |update| {
            recorded.push(update);
            Ok(())
        });
        assert_eq!(loads.get(), 2);
        assert!(observation.stamp.is_none());
        assert_eq!(recorded, [Err("offline".into())]);
        observation.step(stamp, load, |_| {
            panic!("the same error is not delivered twice")
        });
        assert_eq!(loads.get(), 3);
        assert_eq!(recorded.len(), 1);
    }

    #[test]
    fn permanent_damage_is_cached_while_full_delivery_remains_pending() {
        let mut observation = Observation::new(Snapshot::default());
        let stamp = Some((1, 20, 3, 4));
        observation.step(
            stamp,
            || Err(LoadError::Permanent("damaged".into())),
            |_| Err(mpsc::TrySendError::Full(())),
        );
        let mut delivered = Vec::new();
        observation.step(
            stamp,
            || panic!("damage is cached"),
            |update| {
                delivered.push(update);
                Ok(())
            },
        );
        assert_eq!(delivered, [Err("damaged".into())]);
        observation.step(
            stamp,
            || panic!("damage is cached"),
            |_| panic!("no duplicate"),
        );
        assert!(!observation.step(
            Some((2, 20, 3, 4)),
            || Ok(Snapshot::default()),
            |_| Err(mpsc::TrySendError::Disconnected(()))
        ));
    }

    #[test]
    fn publication_is_atomic_and_stale_apply_cannot_replace_a_newer_choice() {
        let fixture = Fixture::new();
        let mut choice = Preferences {
            accent: Accent::from_rgb([90, 200, 183]),
            ..Preferences::default()
        };
        choice
            .outputs
            .insert("DP-1".into(), Background::Solid { rgb: [1, 2, 3] });
        let saved = fixture.0.commit(0, choice.clone()).unwrap();
        assert_eq!(fixture.0.load().unwrap(), saved);
        assert!(fixture
            .0
            .commit(0, Preferences::default())
            .unwrap_err()
            .contains("another window"));
        assert_eq!(fixture.0.load().unwrap(), saved);
        let staged = fixture
            .0
            .directory
            .join(format!(".preferences-{}.tmp", std::process::id()));
        fs::create_dir(&staged).unwrap();
        assert!(fixture.0.commit(1, Preferences::default()).is_err());
        assert_eq!(fixture.0.load().unwrap().preferences, choice);
        fs::remove_dir(staged).unwrap();
        choice.apply_to_all(Background::BuiltIn);
        assert!(choice.outputs.is_empty());
        assert_eq!(fixture.0.commit(1, choice).unwrap().revision, 2);
    }

    #[test]
    fn a_commit_publishes_the_chosen_theme_before_the_preferences_that_choose_it() {
        use crate::appearance::theme::{Theme, ThemeName};
        let fixture = Fixture::new();
        let choice = Preferences {
            accent: Accent::from_rgb([90, 200, 183]),
            ..Preferences::default()
        };
        let saved = fixture.0.commit(0, choice.clone()).unwrap();
        let published = saved.theme.clone().expect("the commit published a theme");
        assert!(published.describes(&choice));
        assert_eq!(
            published.theme,
            Theme::original().resolved(choice.accent),
            "published resolved, accent and all"
        );
        assert_eq!(
            fixture.0.load().unwrap(),
            saved,
            "a reader finds it beside them"
        );
        let written = fs::read(fixture.0.theme_path()).unwrap();
        assert_eq!(Published::read(&written).unwrap(), *published);

        let other = Preferences {
            theme: ThemeName::new("neon").unwrap(),
            ..Preferences::default()
        };
        let stale = Published::of(&other).to_bytes().unwrap();
        seeddesk_atomic_file::write(fixture.0.theme_path(), &stale).unwrap();
        assert_eq!(fixture.0.load().unwrap().theme, None);
        seeddesk_atomic_file::write(fixture.0.theme_path(), b"{").unwrap();
        let loaded = fixture.0.load().unwrap();
        assert_eq!((loaded.revision, loaded.theme), (1, None));
    }

    #[test]
    fn republishing_an_unchanged_theme_writes_nothing_and_a_changed_one_reaches_running_readers() {
        let fixture = Fixture::new();
        fixture.0.commit(0, Preferences::default()).unwrap();
        let inode = || fs::metadata(fixture.0.theme_path()).unwrap().ino();
        let before = inode();
        fixture.0.publish_theme(&Preferences::default()).unwrap();
        assert_eq!(inode(), before, "an unchanged document is left in place");

        // A newer SeedDesk republishes Original with values the reader has
        // not seen; the preferences themselves do not change.
        let mut client = Client::new(fixture.0.clone()).unwrap();
        let mut newer = Published::of(&Preferences::default());
        newer.theme.palette.shell.panel = crate::appearance::theme::Color::rgb(9, 9, 9);
        seeddesk_atomic_file::write(fixture.0.theme_path(), newer.to_bytes().unwrap()).unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while client.snapshot().theme.as_deref() != Some(&newer) {
            let Some(within) = seeddesk_test_seal::hang_guard::remaining(deadline) else {
                break;
            };
            client.await_update(within, crate::clock::behaviour());
        }
        assert_eq!(client.snapshot().theme.as_deref(), Some(&newer));
        assert_eq!(client.snapshot().revision, 1);
        crate::appearance::adopt(Snapshot::default());
    }

    #[test]
    fn damaged_or_newer_documents_are_explicit_errors() {
        let fixture = Fixture::new();
        fixture.0.prepare().unwrap();
        seeddesk_atomic_file::write(fixture.0.path(), b"{").unwrap();
        assert!(fixture.0.load().is_err());
        let newer = Snapshot {
            schema: 2,
            ..Snapshot::default()
        };
        seeddesk_atomic_file::write(fixture.0.path(), serde_json::to_vec(&newer).unwrap()).unwrap();
        assert!(fixture
            .0
            .load()
            .unwrap_err()
            .contains("different SeedDesk version"));
    }

    #[test]
    fn only_typography_changes_request_layout_rebuilds() {
        let fixture = Fixture::new();
        let mut client = Client::new(fixture.0.clone()).unwrap();
        let wait = |client: &mut Client, revision| {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
            while client.snapshot().revision != revision {
                let Some(within) = seeddesk_test_seal::hang_guard::remaining(deadline) else {
                    break;
                };
                client.await_update(within, crate::clock::behaviour());
            }
            assert_eq!(client.snapshot().revision, revision);
        };
        let mut preferences = Preferences {
            accent: Accent::from_rgb([236, 150, 183]),
            ..Preferences::default()
        };
        fixture.0.commit(0, preferences.clone()).unwrap();
        wait(&mut client, 1);
        assert!(!client.layout_changed());
        assert!(!client.settling());
        preferences.background = Background::Solid { rgb: [15, 20, 25] };
        fixture.0.commit(1, preferences.clone()).unwrap();
        wait(&mut client, 2);
        assert!(!client.layout_changed());
        preferences.text_size = TextSize::LARGEST;
        fixture.0.commit(2, preferences).unwrap();
        wait(&mut client, 3);
        assert!(client.layout_changed());
        assert!(client.settling());
        assert!(client.poll(crate::clock::behaviour() + crate::appearance::TARGET_SETTLE));
        assert!(
            !client.layout_changed(),
            "settling ends with a repaint only"
        );
        seeddesk_atomic_file::write(fixture.0.path(), b"broken preferences").unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while client.error().is_none() {
            let Some(within) = seeddesk_test_seal::hang_guard::remaining(deadline) else {
                break;
            };
            client.await_update(within, crate::clock::behaviour());
        }
        assert!(client.error().is_some());
        assert!(!client.layout_changed());
        assert_eq!(client.snapshot().revision, 3);
        crate::appearance::adopt(Snapshot::default());
    }

    #[test]
    fn appearance_store_child() {
        let Some(directory) = std::env::var_os("SEEDDESK_APPEARANCE_TEST_CHILD") else {
            return;
        };
        Store::new(directory.into())
            .commit(
                0,
                Preferences {
                    text_size: TextSize::LARGEST,
                    accent: Accent::from_rgb([236, 150, 183]),
                    ..Preferences::default()
                },
            )
            .unwrap();
    }

    #[test]
    fn an_existing_client_observes_another_process_and_a_new_client_starts_current() {
        let fixture = Fixture::new();
        let mut client = Client::new(fixture.0.clone()).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "appearance::store::tests::appearance_store_child",
            ])
            .env("SEEDDESK_APPEARANCE_TEST_CHILD", &fixture.0.directory)
            .status()
            .unwrap();
        assert!(status.success());
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while client.snapshot().revision == 0 {
            let Some(within) = seeddesk_test_seal::hang_guard::remaining(deadline) else {
                break;
            };
            client.await_update(within, crate::clock::behaviour());
        }
        assert_eq!(client.snapshot().preferences.text_size, TextSize::LARGEST);
        assert!(client.settling());
        let later = Client::new(fixture.0.clone()).unwrap();
        assert_eq!(later.snapshot(), client.snapshot());
        assert!(!later.settling());
        assert!(client.poll(crate::clock::behaviour() + crate::appearance::TARGET_SETTLE));
        assert!(!client.settling());
        crate::appearance::adopt(Snapshot::default());
    }
}
