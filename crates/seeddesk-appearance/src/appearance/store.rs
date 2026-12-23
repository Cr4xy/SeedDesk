use super::theme::{
    repository, theme_bundle_fonts_key, Published, Theme, ThemeBundleFontsKey, MAX_PUBLISHED_BYTES,
};
use super::{directory_for_home, Preferences, Snapshot};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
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
    home: Option<PathBuf>,
    stamp: Option<FileStamp>,
    delivered: Result<Snapshot, String>,
    delivered_fonts: Option<ThemeBundleFontsKey>,
    pending: Option<(Result<Snapshot, String>, Option<ThemeBundleFontsKey>)>,
}
impl Observation {
    #[cfg(test)]
    fn new(snapshot: Snapshot) -> Self {
        let initial_fonts = bundle_fonts_for_snapshot(&snapshot, None);
        Self::with_home(snapshot, initial_fonts, None)
    }
    fn with_home(
        snapshot: Snapshot,
        delivered_fonts: ThemeBundleFontsKey,
        home: Option<PathBuf>,
    ) -> Self {
        Self {
            home,
            stamp: None,
            delivered: Ok(snapshot),
            delivered_fonts: Some(delivered_fonts),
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
            let next_fonts = update
                .as_ref()
                .ok()
                .map(|snapshot| bundle_fonts_for_snapshot(snapshot, self.home.as_deref()));
            let changed =
                !same_observation(&update, &self.delivered) || next_fonts != self.delivered_fonts;
            self.pending = changed.then_some((update, next_fonts));
        }
        if let Some((update, _)) = self.pending.as_ref() {
            match deliver(update.clone()) {
                Ok(()) => {
                    let (delivered, delivered_fonts) = self.pending.take().unwrap();
                    self.delivered = delivered;
                    self.delivered_fonts = delivered_fonts;
                }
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

fn watch_paths(store: &Store, home: Option<&Path>) -> Result<seeddesk_wait::Paths, std::io::Error> {
    if let Some(home) = home {
        if let Ok(paths) = seeddesk_wait::Paths::new([
            store.path(),
            store.theme_path(),
            repository::catalogue_path(home),
            repository::preview_path(home),
            repository::repository_list_path(home),
        ]) {
            return Ok(paths);
        }
    }
    seeddesk_wait::Paths::new([store.path(), store.theme_path()])
}

fn file_stamp(store: &Store, home: Option<&Path>) -> FileStamp {
    let stamp = |path: PathBuf| {
        fs::metadata(path)
            .ok()
            .map(|m| (m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
    };
    // Fold theme.json and repository theme catalogue stamps into the digest so
    // theme-only and bundle-font-only updates trigger a reload even when
    // theme.json (which omits `bundle`) stays byte-identical.
    let extra = {
        use std::hash::{Hash, Hasher};
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        stamp(store.theme_path()).hash(&mut digest);
        if let Some(home) = home {
            stamp(repository::catalogue_path(home)).hash(&mut digest);
            stamp(repository::preview_path(home)).hash(&mut digest);
            stamp(repository::repository_list_path(home)).hash(&mut digest);
        }
        digest.finish()
    };
    stamp(store.path()).map(|(inode, length, seconds, nanoseconds)| {
        (inode, length, seconds, nanoseconds ^ extra as i64)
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
    bundle_fonts: ThemeBundleFontsKey,
    home: Option<PathBuf>,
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
        let home = repository::bundle_home();
        let changes = watch_paths(&store, home.as_deref()).map_err(|e| e.to_string())?;
        let snapshot = store.load()?;
        let initial_fonts = bundle_fonts_for_snapshot(&snapshot, home.as_deref());
        super::adopt(snapshot.clone());
        let reread_store = store.clone();
        let (sender, updates) = mpsc::sync_channel(1);
        let stop = Arc::new(seeddesk_wait::Flag::new().map_err(|e| e.to_string())?);
        let stopped = Arc::clone(&stop);
        let consumed = Arc::new(seeddesk_wait::Wake::new().map_err(|e| e.to_string())?);
        let receipt = Arc::clone(&consumed);
        let initial = snapshot.clone();
        let worker_fonts = initial_fonts.clone();
        let worker_home = home.clone();
        let worker = thread::Builder::new()
            .name("appearance-reader".into())
            .spawn(move || {
                let mut observation =
                    Observation::with_home(initial, worker_fonts, worker_home.clone());
                let mut changes = Some(changes);
                let mut watch_error = None;
                loop {
                    receipt.clear().ok();
                    if stopped.is_raised() {
                        break;
                    }
                    if changes.is_none() {
                        match watch_paths(&store, worker_home.as_deref()) {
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
                        file_stamp(&store, worker_home.as_deref()),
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
            bundle_fonts: initial_fonts,
            home,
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
                Ok(snapshot) => {
                    let home = repository::bundle_home().or_else(|| self.home.clone());
                    let next_fonts = bundle_fonts_for_snapshot(&snapshot, home.as_deref());
                    if self.error.is_none()
                        && next_fonts == self.bundle_fonts
                        && self.reread.is_some_and(|floor| {
                            snapshot.revision < floor || snapshot == self.snapshot
                        })
                    {
                        next = self.updates.try_recv().ok();
                        continue;
                    }
                    let layout_changed = snapshot.preferences.interface_font
                        != self.snapshot.preferences.interface_font
                        || snapshot.preferences.monospace_font
                            != self.snapshot.preferences.monospace_font
                        || snapshot.preferences.text_size != self.snapshot.preferences.text_size
                        || next_fonts != self.bundle_fonts
                        || lays_out_differently_with_home(
                            &snapshot,
                            &self.snapshot,
                            home.as_deref(),
                        );
                    self.snapshot = snapshot;
                    self.bundle_fonts = next_fonts;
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

fn bundle_fonts_for_snapshot(snapshot: &Snapshot, home: Option<&Path>) -> ThemeBundleFontsKey {
    let theme = if snapshot.theme.is_none()
        && repository::split_reference(snapshot.preferences.theme.as_str()).is_some()
    {
        repository::resolve_entry_with_home(snapshot.preferences.theme.as_str(), home)
            .map(|entry| (*entry.theme).clone())
            .unwrap_or_else(|| Theme::chosen(&snapshot.preferences, None))
    } else {
        Theme::chosen(&snapshot.preferences, snapshot.theme.as_deref())
    };
    theme_bundle_fonts_key(&theme, home)
}

#[cfg(test)]
fn lays_out_differently(one: &Snapshot, other: &Snapshot) -> bool {
    lays_out_differently_with_home(one, other, repository::bundle_home().as_deref())
}

fn lays_out_differently_with_home(one: &Snapshot, other: &Snapshot, home: Option<&Path>) -> bool {
    if bundle_fonts_for_snapshot(one, home) != bundle_fonts_for_snapshot(other, home) {
        return true;
    }
    if one.preferences.theme == other.preferences.theme && one.theme == other.theme {
        return false;
    }
    let one_theme = Theme::chosen(&one.preferences, one.theme.as_deref());
    let other_theme = Theme::chosen(&other.preferences, other.theme.as_deref());
    one_theme.typography != other_theme.typography
        || one_theme.spacing != other_theme.spacing
        || one_theme.shape != other_theme.shape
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

    #[test]
    fn repo_theme_bundle_font_switches_and_same_theme_font_updates_trigger_layout_changed() {
        use crate::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use crate::appearance::theme::ThemeName;

        let home = std::env::temp_dir().join(format!(
            "seeddesk-store-m2-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(repository::catalogue_path(&home).parent().unwrap()).unwrap();
        fs::create_dir_all(repository::repository_list_path(&home).parent().unwrap()).unwrap();

        // Register a co-dev repository so the standalone CatalogueCache admits its entries.
        let repos_json = serde_json::json!({
            "schema": 2,
            "repositories": [{
                "name": "demo",
                "url": "https://example.invalid/demo.git",
                "trust": "co_dev"
            }]
        });
        seeddesk_atomic_file::write(
            repository::repository_list_path(&home),
            serde_json::to_vec(&repos_json).unwrap(),
        )
        .unwrap();

        let make_local_theme = |id: &str, font_sha: &str| {
            let mut theme = Theme::original();
            theme.name = id.to_owned();
            theme.label = id.to_owned();
            theme.bundle = Some(ThemeBundleSpec {
                bundle_schema: BUNDLE_SCHEMA,
                assets: vec![BundleAsset {
                    id: "ui-font".into(),
                    kind: BundleAssetKind::Font,
                    path: "assets/ui.ttf".into(),
                    sha256: font_sha.to_owned(),
                    max_bytes: 1024,
                }],
                materials: Vec::new(),
                wasm: None,
                accent: None,
                background_image: None,
                fonts: BundleFonts {
                    interface: Some("ui-font".into()),
                    heading: None,
                    display: None,
                    monospace: None,
                },
            });
            theme
        };

        let commit_1 = "0123456789abcdef0123456789abcdef01234567";
        let commit_2 = "fedcba9876543210fedcba9876543210fedcba98";
        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        let sha_a_v2 = "c".repeat(64);
        let ref_a = repository::reference("demo", "fonta").unwrap();
        let ref_b = repository::reference("demo", "fontb").unwrap();
        let theme_a = make_local_theme("fonta", &sha_a);
        let theme_b = make_local_theme("fontb", &sha_b);

        let write_catalogue = |entries: Vec<(&str, &str, &Theme)>| {
            let catalogue = repository::RepositoryThemes {
                schema: repository::CATALOGUE_SCHEMA,
                themes: entries
                    .into_iter()
                    .map(|(id, commit, theme)| repository::RepositoryTheme {
                        repository: "demo".into(),
                        id: id.to_owned(),
                        commit: commit.to_owned(),
                        request: None,
                        theme: theme.clone(),
                    })
                    .collect(),
            };
            seeddesk_atomic_file::write(
                repository::catalogue_path(&home),
                catalogue.to_bytes().unwrap(),
            )
            .unwrap();
        };
        write_catalogue(vec![
            ("fonta", commit_1, &theme_a),
            ("fontb", commit_1, &theme_b),
        ]);

        // Clear thread-local `available()` so resolution goes strictly through
        // `home`'s stamp-checked CatalogueCache, just like standalone apps.
        let previous_available = repository::available();
        let previous_home = repository::bundle_home();
        repository::adopt_available(Arc::new(repository::AvailableThemes::default()));
        repository::adopt_bundle_home(Some(home.clone()));

        // Case 1: Switching between two repository themes differing ONLY in
        // `bundle.fonts` (published theme.json strips `bundle` on both) MUST
        // report `lays_out_differently == true`.
        let mut qualified_a = theme_a.clone();
        qualified_a.name = ref_a.clone();
        let mut qualified_b = theme_b.clone();
        qualified_b.name = ref_b.clone();
        let pub_a = Published::read(
            &Published {
                accent: Accent::ORIGINAL,
                theme: qualified_a,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
        let pub_b = Published::read(
            &Published {
                accent: Accent::ORIGINAL,
                theme: qualified_b,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
        assert!(pub_a.theme.bundle.is_none());
        assert!(pub_b.theme.bundle.is_none());
        let mut snap_a = Snapshot::default();
        snap_a.preferences.theme = ThemeName::new(&ref_a).unwrap();
        snap_a.theme = Some(Arc::new(pub_a));
        let mut snap_b = Snapshot::default();
        snap_b.preferences.theme = ThemeName::new(&ref_b).unwrap();
        snap_b.theme = Some(Arc::new(pub_b));
        assert!(
            lays_out_differently(&snap_a, &snap_b),
            "switching repo themes differing only in bundle.fonts must trigger layout_changed"
        );

        // Case 2: Updating ONLY the font SHA-256 / commit of the SAME active
        // repository theme in catalog.json (while preferences.json and
        // theme.json stay byte-identical!) notifies Client and sets layout_changed.
        let store = Store::new(home.join(".config/seeddesk/appearance"));
        // Simulate desktop publishing preferences.json + theme.json (with bundle stripped)
        // using its loaded catalogue, then clear `available()` to simulate a standalone app.
        let mut desktop_cache = repository::CatalogueCache::new(home.clone());
        desktop_cache.refresh();
        repository::adopt_available(desktop_cache.snapshot());
        store
            .commit(
                0,
                Preferences {
                    theme: ThemeName::new(&ref_a).unwrap(),
                    ..Preferences::default()
                },
            )
            .unwrap();
        repository::adopt_available(Arc::new(repository::AvailableThemes::default()));
        let mut client = Client::new(store).unwrap();
        assert_eq!(
            client
                .snapshot()
                .theme
                .as_ref()
                .map(|p| (p.theme.name.as_str(), p.theme.bundle.is_none())),
            Some((ref_a.as_str(), true))
        );
        assert!(!client.layout_changed());

        let theme_a_v2 = make_local_theme("fonta", &sha_a_v2);
        write_catalogue(vec![
            ("fonta", commit_2, &theme_a_v2),
            ("fontb", commit_1, &theme_b),
        ]);
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        while !client.layout_changed() {
            let Some(within) = seeddesk_test_seal::hang_guard::remaining(deadline) else {
                break;
            };
            client.await_update(within, crate::clock::behaviour());
        }
        assert!(
            client.layout_changed(),
            "same-theme font SHA/commit update in catalog.json must wake Client and set layout_changed"
        );
        drop(client);

        // Regression test for the startup race: if catalog.json already moved
        // to v2 after Client::notifying computed initial_fonts (v1) but before
        // the background worker constructs Observation::with_home, the worker
        // must still detect v2 != v1 on its first step and deliver the update.
        let snapshot_v1 = Snapshot {
            preferences: Preferences {
                theme: ThemeName::new(&ref_a).unwrap(),
                ..Preferences::default()
            },
            ..Snapshot::default()
        };
        let fonts_v1 = bundle_fonts_for_snapshot(&snapshot_v1, Some(&home));
        let theme_a_v3 = make_local_theme("fonta", &"d".repeat(64));
        write_catalogue(vec![
            ("fonta", commit_1, &theme_a_v3),
            ("fontb", commit_1, &theme_b),
        ]);
        let mut observation =
            Observation::with_home(snapshot_v1.clone(), fonts_v1, Some(home.clone()));
        let mut delivered = Vec::new();
        assert!(observation.step(
            Some((1, 2, 3, 4)),
            || Ok(snapshot_v1.clone()),
            |update| {
                delivered.push(update);
                Ok(())
            },
        ));
        assert_eq!(
            delivered.len(),
            1,
            "catalogue update written before worker thread starts must still be delivered"
        );

        crate::appearance::adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = fs::remove_dir_all(&home);
    }
}
