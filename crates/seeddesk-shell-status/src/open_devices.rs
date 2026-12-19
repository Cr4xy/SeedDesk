//! Whether the kernel says any sound-card microphone or camera device is open.
//!
//! A program with direct device access (`/dev/snd` or `/dev/video*`) can bypass
//! the sound and media servers completely. One observer thread watches both
//! kinds of device for short openings and checks the kernel once a second on a
//! single timer:
//! - built-in and USB microphones via `/dev/snd` and
//!   `/proc/asound/card*/pcm*c/sub*/status`;
//! - camera devices via `/sys/class/video4linux`, `/dev/video*`, and
//!   `/sys/module/videodev/{refcnt,holders}`.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs, io,
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    thread,
    time::Duration,
};

use seeddesk_core::clock::{self, Timer};
use seeddesk_wait::{Bound, Change, Changes, Flag, Forever, Interest, Shared};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenMicrophones {
    pub open: bool,
    /// One was opened since the desktop last asked.
    pub opened: bool,
    /// The kernel cannot be asked, or an opening may have been missed.
    pub unchecked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenCameras {
    pub open: bool,
    /// A camera device was opened, or a new one appeared, since the desktop last asked.
    pub opened: bool,
    /// The kernel cannot be asked, or an opening may have been missed.
    pub unchecked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    open: bool,
    unchecked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MicWatch {
    /// Watching the sound-device folder (`/dev/snd`) for openings.
    Devices(i32),
    /// The sound-device folder was missing; watching its parent for it to appear.
    Parent(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MicHeard {
    Nothing,
    Opened,
    Rewatch,
}

#[derive(Default)]
struct CameraWatches {
    /// Current watch on the video-device folder (`/dev`) for appearing/disappearing `video*` nodes.
    devices_dir: Option<i32>,
    /// Current per-file open watches on counted `video*` devices: watch key -> file name.
    files: BTreeMap<i32, OsString>,
    has_cameras: bool,
    /// Set at start and after a `video*` change or watch loss so ordinary 1 s looks
    /// never list `/sys/class/video4linux`.
    need_scan: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CameraHeard {
    Nothing,
    Opened,
    Rewatch {
        /// Whether to set `opened` and `open` at once (true except for a removal alone).
        mark_opened: bool,
        dir_invalidated: bool,
    },
}

struct Paths {
    sound_devices: PathBuf,
    sound_status: PathBuf,
    video_class: PathBuf,
    video_devices: PathBuf,
    video_core: PathBuf,
}

impl Paths {
    fn from_root(root: &Path) -> Self {
        Self {
            sound_devices: root.join("dev/snd"),
            sound_status: root.join("proc/asound"),
            video_class: root.join("sys/class/video4linux"),
            video_devices: root.join("dev"),
            video_core: root.join("sys/module/videodev"),
        }
    }

    fn host() -> Self {
        // Only a fault-injection generation reads the sealed headless
        // session's own device tree instead of the live host machine's audio
        // and video nodes. Production always inspects the host kernel paths.
        #[cfg(feature = "fault-injection")]
        if let Some(root) = std::env::var_os("SEEDDESK_TEST_HOST_KERNEL_ROOT") {
            return Self::from_root(Path::new(&root));
        }
        Self::from_root(Path::new("/"))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mailbox {
    microphones: OpenMicrophones,
    cameras: OpenCameras,
    looks: u64,
}

impl Mailbox {
    fn initial(microphones_unchecked: bool, cameras_unchecked: bool) -> Self {
        Self {
            microphones: OpenMicrophones {
                unchecked: microphones_unchecked,
                ..OpenMicrophones::default()
            },
            cameras: OpenCameras {
                unchecked: cameras_unchecked,
                ..OpenCameras::default()
            },
            looks: 0,
        }
    }
}

struct Host {
    mailbox: Arc<Shared<Mailbox>>,
}

static HOST: OnceLock<Host> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static STAND_IN_MICROPHONES: std::cell::RefCell<Option<OpenMicrophones>> =
        const { std::cell::RefCell::new(None) };
    static STAND_IN_CAMERAS: std::cell::RefCell<Option<OpenCameras>> =
        const { std::cell::RefCell::new(None) };
}

const LOOK_INTERVAL: Duration = Duration::from_secs(1);
const LOOK_TIMER: Timer = Timer::named("shell_status.open_devices_look");

/// Starts the microphone/camera watch thread after checking only folder presence (/proc/asound,
/// /sys/class/video4linux + stat on /dev/video*, taking no device lock).
/// Absent hardware starts quiet; present hardware starts unchecked until the first look completes.
pub fn adopt() {
    HOST.get_or_init(|| start(Paths::host()));
}

/// Returns the current microphone reading and clears `opened`.
///
/// Without a running host (or in tests without a stand-in), returns the quiet
/// default.
pub fn take_microphones() -> OpenMicrophones {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(reading) = STAND_IN_MICROPHONES.with(|held| {
        let mut held = held.borrow_mut();
        let current = held.as_mut()?;
        let taken = *current;
        current.opened = false;
        Some(taken)
    }) {
        return reading;
    }
    let Some(host) = HOST.get() else {
        return OpenMicrophones::default();
    };
    host.mailbox.update(|state| {
        let taken = state.microphones;
        state.microphones.opened = false;
        taken
    })
}

/// Returns the current camera-device reading and clears `opened`.
///
/// Without a running host (or in tests without a stand-in), returns the quiet
/// default.
pub fn take_cameras() -> OpenCameras {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(reading) = STAND_IN_CAMERAS.with(|held| {
        let mut held = held.borrow_mut();
        let current = held.as_mut()?;
        let taken = *current;
        current.opened = false;
        Some(taken)
    }) {
        return reading;
    }
    let Some(host) = HOST.get() else {
        return OpenCameras::default();
    };
    host.mailbox.update(|state| {
        let taken = state.cameras;
        state.cameras.opened = false;
        taken
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in_microphones(reading: OpenMicrophones) {
    STAND_IN_MICROPHONES.with(|held| {
        *held.borrow_mut() = Some(reading);
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn stand_in_cameras(reading: OpenCameras) {
    STAND_IN_CAMERAS.with(|held| {
        *held.borrow_mut() = Some(reading);
    });
}

fn start(paths: Paths) -> Host {
    let mic_unchecked = initial_microphone_unchecked(&paths.sound_status);
    let cam_unchecked = initial_camera_unchecked(&paths.video_class, &paths.video_devices);
    let mailbox = Arc::new(Shared::new(Mailbox::initial(mic_unchecked, cam_unchecked)));
    let published = Arc::clone(&mailbox);
    let spawned = thread::Builder::new()
        .name("open-devices".to_owned())
        .spawn(move || observe(&paths, &published, None));
    if spawned.is_err() {
        mailbox.update(|state| {
            state.microphones.unchecked = true;
            state.cameras.unchecked = true;
        });
    }
    Host { mailbox }
}

/// Lists only the card and capture-device folders under `status`, without
/// reading any substream status file.
fn initial_microphone_unchecked(status: &Path) -> bool {
    let entries = match fs::read_dir(status) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        if !is_card_dir(&entry.file_name()) {
            continue;
        }
        let card_entries = match fs::read_dir(entry.path()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return true,
        };
        for pcm_entry in card_entries {
            let Ok(pcm_entry) = pcm_entry else {
                return true;
            };
            if is_capture_pcm_dir(&pcm_entry.file_name()) {
                return true;
            }
        }
    }
    false
}

/// Lists `class` (`/sys/class/video4linux`) and checks each `video*` name with
/// `stat` in `devices` (`/dev`), never listing `devices`. A missing `class`
/// folder or no matching device yields an empty list.
fn cameras(class: &Path, devices: &Path) -> io::Result<Vec<OsString>> {
    let entries = match fs::read_dir(class) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !is_video_device_name(&name) {
            continue;
        }
        match fs::metadata(devices.join(&name)) {
            Ok(_) => found.push(name),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    found.sort();
    Ok(found)
}

fn initial_camera_unchecked(class: &Path, devices: &Path) -> bool {
    match cameras(class, devices) {
        Ok(found) => !found.is_empty(),
        Err(_) => true,
    }
}

/// Never list /dev/snd (inotify leaks timing to sandboxes; Flatpak isolates /proc), and ignore
/// opener PID since status only keeps the first opener.
fn look_microphones(status: &Path) -> Look {
    let entries = match fs::read_dir(status) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Look::default(),
        Err(_) => {
            return Look {
                open: false,
                unchecked: true,
            }
        }
    };
    let mut open = false;
    let mut unchecked = false;
    for entry in entries {
        let Ok(entry) = entry else {
            unchecked = true;
            continue;
        };
        if !is_card_dir(&entry.file_name()) {
            continue;
        }
        let card_entries = match fs::read_dir(entry.path()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                unchecked = true;
                continue;
            }
        };
        for pcm_entry in card_entries {
            let Ok(pcm_entry) = pcm_entry else {
                unchecked = true;
                continue;
            };
            if !is_capture_pcm_dir(&pcm_entry.file_name()) {
                continue;
            }
            let sub_entries = match fs::read_dir(pcm_entry.path()) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    unchecked = true;
                    continue;
                }
            };
            let mut substreams = 0usize;
            for sub_entry in sub_entries {
                let Ok(sub_entry) = sub_entry else {
                    unchecked = true;
                    continue;
                };
                if !is_substream_dir(&sub_entry.file_name()) {
                    continue;
                }
                substreams += 1;
                match fs::read_to_string(sub_entry.path().join("status")) {
                    Ok(content) => {
                        if content.lines().next() != Some("closed") {
                            open = true;
                        }
                    }
                    Err(_) => unchecked = true,
                }
            }
            if substreams == 0 {
                unchecked = true;
            }
        }
    }
    Look { open, unchecked }
}

/// Check videodev refcnt > holders (openings track the registering module, not always the driver).
/// Never read /sys/class: Flatpak exposes it to sandboxes, unlike /sys/module.
fn look_cameras(core: &Path) -> Look {
    let Ok(refcnt_text) = fs::read_to_string(core.join("refcnt")) else {
        return Look {
            open: false,
            unchecked: true,
        };
    };
    let trimmed = refcnt_text.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Look {
            open: false,
            unchecked: true,
        };
    }
    let Ok(refcnt) = trimmed.parse::<usize>() else {
        return Look {
            open: false,
            unchecked: true,
        };
    };
    let Ok(holder_entries) = fs::read_dir(core.join("holders")) else {
        return Look {
            open: false,
            unchecked: true,
        };
    };
    let mut holders = 0usize;
    for entry in holder_entries {
        if entry.is_err() {
            return Look {
                open: false,
                unchecked: true,
            };
        }
        holders += 1;
    }
    Look {
        open: refcnt > holders,
        unchecked: false,
    }
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_card_dir(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("card"))
        .is_some_and(is_digits)
}

fn is_capture_pcm_dir(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("pcm"))
        .and_then(|rest| rest.strip_suffix('c'))
        .is_some_and(is_digits)
}

fn is_substream_dir(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("sub"))
        .is_some_and(is_digits)
}

fn is_capture_device_node(name: &OsStr) -> bool {
    let Some(rest) = name.to_str().and_then(|name| name.strip_prefix("pcmC")) else {
        return false;
    };
    let Some(rest) = rest.strip_suffix('c') else {
        return false;
    };
    let Some((card, device)) = rest.split_once('D') else {
        return false;
    };
    is_digits(card) && is_digits(device)
}

fn is_video_device_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| name.starts_with("video"))
}

fn mic_heard(batch: &[Change], watch: Option<MicWatch>, devices_name: Option<&OsStr>) -> MicHeard {
    let mut strongest = MicHeard::Nothing;
    for change in batch {
        let outcome = if change.invalidated {
            if change.key < 0 {
                match watch {
                    Some(MicWatch::Parent(_)) => MicHeard::Rewatch,
                    _ => MicHeard::Opened,
                }
            } else if matches!(
                watch,
                Some(MicWatch::Devices(key) | MicWatch::Parent(key)) if change.key == key
            ) {
                MicHeard::Rewatch
            } else {
                // End of a watch that is no longer the current one.
                MicHeard::Nothing
            }
        } else {
            match watch {
                Some(MicWatch::Devices(key)) if change.key == key => {
                    if change.opened && change.name.as_deref().is_some_and(is_capture_device_node) {
                        MicHeard::Opened
                    } else {
                        MicHeard::Nothing
                    }
                }
                Some(MicWatch::Parent(key)) if change.key == key => {
                    if !change.removed
                        && change.name.is_some()
                        && change.name.as_deref() == devices_name
                    {
                        MicHeard::Rewatch
                    } else {
                        MicHeard::Nothing
                    }
                }
                _ => MicHeard::Nothing,
            }
        };
        strongest = strongest.max(outcome);
    }
    strongest
}

fn camera_heard(
    batch: &[Change],
    devices_dir: Option<i32>,
    file_watches: &mut BTreeMap<i32, OsString>,
) -> CameraHeard {
    let mut rewatch = false;
    let mut mark_opened = false;
    let mut dir_invalidated = false;
    let mut opened = false;
    let mut forgotten = Vec::new();

    for change in batch {
        if change.key < 0 {
            rewatch = true;
            mark_opened = true;
        } else if devices_dir == Some(change.key) {
            if change.invalidated {
                rewatch = true;
                mark_opened = true;
                dir_invalidated = true;
            } else if change.name.as_deref().is_some_and(is_video_device_name) {
                if change.created || change.settled {
                    rewatch = true;
                    mark_opened = true;
                } else if change.removed {
                    rewatch = true;
                }
            }
        } else if file_watches.contains_key(&change.key) {
            if change.invalidated {
                forgotten.push(change.key);
            } else if change.opened {
                opened = true;
            }
        }
    }

    for key in forgotten {
        file_watches.remove(&key);
    }

    if rewatch {
        CameraHeard::Rewatch {
            mark_opened: mark_opened || opened,
            dir_invalidated,
        }
    } else if opened {
        CameraHeard::Opened
    } else {
        CameraHeard::Nothing
    }
}

struct UncheckedOnDrop<'a>(&'a Shared<Mailbox>);

impl Drop for UncheckedOnDrop<'_> {
    fn drop(&mut self) {
        self.0.update(|state| {
            state.microphones.unchecked = true;
            state.cameras.unchecked = true;
        });
    }
}

enum WaitOutcome {
    Ready,
    Expired,
    Stopped,
}

fn wait_for_changes(
    changes: &Changes,
    stop: Option<&Flag>,
    bound: &impl Bound,
) -> io::Result<WaitOutcome> {
    if let Some(stop) = stop {
        match seeddesk_wait::first_ready(
            &[
                (stop.as_fd(), Interest::Readable),
                (changes.as_fd(), Interest::Readable),
            ],
            bound,
        )? {
            Some(0) => Ok(WaitOutcome::Stopped),
            Some(_) => Ok(WaitOutcome::Ready),
            None => Ok(WaitOutcome::Expired),
        }
    } else if seeddesk_wait::ready(changes, Interest::Readable, bound)? {
        Ok(WaitOutcome::Ready)
    } else {
        Ok(WaitOutcome::Expired)
    }
}

fn unwatch_if_unused(
    changes: &Changes,
    key: i32,
    mic_watch: Option<MicWatch>,
    cameras: &CameraWatches,
) {
    let used_by_mic = matches!(
        mic_watch,
        Some(MicWatch::Devices(k) | MicWatch::Parent(k)) if k == key
    );
    let used_by_camera = cameras.devices_dir == Some(key) || cameras.files.contains_key(&key);
    if !used_by_mic && !used_by_camera {
        let _ = changes.unwatch(key);
    }
}

fn ensure_mic_watch(
    changes: &Changes,
    devices: &Path,
    current: &mut Option<MicWatch>,
    cameras: &CameraWatches,
) -> bool {
    if matches!(*current, Some(MicWatch::Devices(_))) {
        return false;
    }
    match changes.watch_opens_key(devices) {
        Ok(key) => {
            let old = current.replace(MicWatch::Devices(key));
            if let Some(MicWatch::Parent(parent_key)) = old {
                unwatch_if_unused(changes, parent_key, *current, cameras);
            }
            false
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !matches!(*current, Some(MicWatch::Parent(_))) {
                let Some(parent) = devices.parent() else {
                    *current = None;
                    return true;
                };
                match changes.watch_entries_key(parent) {
                    Ok(parent_key) => *current = Some(MicWatch::Parent(parent_key)),
                    Err(_) => {
                        *current = None;
                        return true;
                    }
                }
            }
            match changes.watch_opens_key(devices) {
                Ok(key) => {
                    let old = current.replace(MicWatch::Devices(key));
                    if let Some(MicWatch::Parent(parent_key)) = old {
                        unwatch_if_unused(changes, parent_key, *current, cameras);
                    }
                    false
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(_) => {
                    if let Some(MicWatch::Parent(parent_key)) = current.take() {
                        unwatch_if_unused(changes, parent_key, *current, cameras);
                    }
                    true
                }
            }
        }
        Err(_) => {
            if let Some(MicWatch::Parent(parent_key)) = current.take() {
                unwatch_if_unused(changes, parent_key, *current, cameras);
            }
            true
        }
    }
}

fn ensure_camera_watches(
    changes: &Changes,
    class: &Path,
    devices: &Path,
    state: &mut CameraWatches,
    mic_watch: Option<MicWatch>,
) -> bool {
    let mut unchecked = false;
    if state.devices_dir.is_none() {
        match changes.watch_entries_key(devices) {
            Ok(key) => {
                state.devices_dir = Some(key);
                state.need_scan = true;
            }
            Err(_) => {
                state.need_scan = true;
                unchecked = true;
            }
        }
    }
    if !state.need_scan {
        return unchecked;
    }
    let found = match cameras(class, devices) {
        Ok(found) => found,
        Err(_) => return true,
    };
    state.has_cameras = !found.is_empty();
    let wanted: BTreeSet<&OsStr> = found.iter().map(OsString::as_os_str).collect();
    let stale_keys: Vec<i32> = state
        .files
        .iter()
        .filter(|(_, name)| !wanted.contains(name.as_os_str()))
        .map(|(&key, _)| key)
        .collect();
    for key in stale_keys {
        state.files.remove(&key);
        unwatch_if_unused(changes, key, mic_watch, state);
    }
    for name in found {
        match changes.watch_file_opens_key(&devices.join(&name)) {
            Ok(key) => {
                state.files.insert(key, name);
            }
            // What this account cannot read, no program of this account can
            // open either, and `refcnt` still covers earlier openings and other
            // accounts. A node that vanished mid-scan is equally harmless.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                ) => {}
            Err(_) => unchecked = true,
        }
    }
    if !unchecked {
        state.need_scan = false;
    }
    unchecked
}

fn observe(paths: &Paths, mailbox: &Shared<Mailbox>, stop: Option<&Flag>) {
    let _guard = UncheckedOnDrop(mailbox);
    let Ok(changes) = Changes::new() else {
        return;
    };
    let sound_devices_name = paths.sound_devices.file_name();
    let mut mic_watch: Option<MicWatch> = None;
    let mut cam_watches = CameraWatches {
        need_scan: true,
        ..CameraWatches::default()
    };

    loop {
        if stop.is_some_and(Flag::is_raised) {
            return;
        }
        let mic_watch_unchecked =
            ensure_mic_watch(&changes, &paths.sound_devices, &mut mic_watch, &cam_watches);
        let cam_watch_unchecked = ensure_camera_watches(
            &changes,
            &paths.video_class,
            &paths.video_devices,
            &mut cam_watches,
            mic_watch,
        );

        // Look after all watches are set so no opening between them is missed.
        let mic_looked = look_microphones(&paths.sound_status);
        let cam_looked = if cam_watches.has_cameras {
            look_cameras(&paths.video_core)
        } else {
            Look::default()
        };
        let mic_unchecked = mic_watch_unchecked || mic_looked.unchecked;
        let cam_unchecked = cam_watch_unchecked || cam_looked.unchecked;

        // The look repeats once a second for three reasons:
        // 1. A close is announced just before the driver releases the device,
        //    so a look right after a close can still see the device as open.
        // 2. The signs must not rely on watch announcements alone: an opening
        //    no watch hears still shows within a second or two.
        // 3. Nothing the device watches report brings the look forward, and
        //    the look lists neither `/dev/snd` nor `/sys/class/video4linux`,
        //    so no program can predict or shift when the look happens.
        //
        // Compute the next look's deadline before publishing `looks` so a
        // caller that observes this look and immediately advances the clock
        // cannot move past the sample the deadline is anchored to.
        let mic_wait_forever =
            matches!(mic_watch, Some(MicWatch::Parent(_))) && !mic_unchecked && !mic_looked.open;
        let cam_wait_forever = !cam_watches.has_cameras && !cam_unchecked && !cam_looked.open;
        let wait_forever = mic_wait_forever && cam_wait_forever;
        let deadline = clock::behaviour() + LOOK_INTERVAL;
        let timer_bound = (!wait_forever).then(|| LOOK_TIMER.until(deadline));

        mailbox.update(|state| {
            state.microphones.open = mic_looked.open;
            state.microphones.unchecked = mic_unchecked;
            state.cameras.open = cam_looked.open;
            state.cameras.unchecked = cam_unchecked;
            state.looks = state.looks.saturating_add(1);
        });

        loop {
            let outcome = match timer_bound.as_ref() {
                Some(bound) => wait_for_changes(&changes, stop, bound),
                None => wait_for_changes(&changes, stop, &Forever),
            };
            match outcome {
                Ok(WaitOutcome::Stopped) => return,
                Ok(WaitOutcome::Expired) => break,
                Ok(WaitOutcome::Ready) => {
                    let Ok(batch) = changes.take() else {
                        return;
                    };
                    let mut rewatch_now = false;
                    match mic_heard(&batch, mic_watch, sound_devices_name) {
                        MicHeard::Nothing => {}
                        MicHeard::Opened => {
                            mailbox.update(|state| {
                                state.microphones.opened = true;
                                state.microphones.open = true;
                            });
                        }
                        MicHeard::Rewatch => {
                            mailbox.update(|state| {
                                state.microphones.opened = true;
                                state.microphones.open = true;
                            });
                            match mic_watch {
                                Some(MicWatch::Devices(key)) => {
                                    mic_watch = None;
                                    unwatch_if_unused(&changes, key, mic_watch, &cam_watches);
                                }
                                Some(MicWatch::Parent(key)) => {
                                    let parent_invalidated = batch
                                        .iter()
                                        .any(|change| change.invalidated && change.key == key);
                                    if parent_invalidated {
                                        mic_watch = None;
                                        unwatch_if_unused(&changes, key, mic_watch, &cam_watches);
                                    }
                                }
                                None => {}
                            }
                            rewatch_now = true;
                        }
                    }

                    match camera_heard(&batch, cam_watches.devices_dir, &mut cam_watches.files) {
                        CameraHeard::Nothing => {}
                        CameraHeard::Opened => {
                            mailbox.update(|state| {
                                state.cameras.opened = true;
                                state.cameras.open = true;
                            });
                        }
                        CameraHeard::Rewatch {
                            mark_opened,
                            dir_invalidated,
                        } => {
                            if mark_opened {
                                mailbox.update(|state| {
                                    state.cameras.opened = true;
                                    state.cameras.open = true;
                                });
                            }
                            if dir_invalidated {
                                if let Some(key) = cam_watches.devices_dir.take() {
                                    unwatch_if_unused(&changes, key, mic_watch, &cam_watches);
                                }
                            }
                            cam_watches.need_scan = true;
                            rewatch_now = true;
                        }
                    }

                    if rewatch_now {
                        break;
                    }
                    // Break once deadline passes because ready() returns immediately while changes
                    // are queued.
                    if !wait_forever && clock::behaviour() >= deadline {
                        break;
                    }
                }
                Err(_) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::clock::harness::HarnessClock;

    const TEST_GUARD: Duration = Duration::from_secs(10);

    fn write_status(status: &Path, relative: &str, contents: &str) {
        let path = status.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        seeddesk_atomic_file::write(&path, contents).unwrap();
    }

    fn write_videodev(core: &Path, refcnt: &str, holders: &[&str]) {
        fs::create_dir_all(core.join("holders")).unwrap();
        seeddesk_atomic_file::write(core.join("refcnt"), refcnt).unwrap();
        for holder in holders {
            seeddesk_atomic_file::write(core.join("holders").join(holder), "").unwrap();
        }
    }

    fn change(key: i32, name: Option<&str>, invalidated: bool, opened: bool) -> Change {
        Change {
            key,
            removed: false,
            name: name.map(Into::into),
            invalidated,
            settled: false,
            created: false,
            opened,
        }
    }

    struct TestObserver {
        mailbox: Arc<Shared<Mailbox>>,
        stop: Arc<Flag>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl TestObserver {
        fn start_paths(paths: Paths) -> Self {
            let mic_unchecked = initial_microphone_unchecked(&paths.sound_status);
            let cam_unchecked = initial_camera_unchecked(&paths.video_class, &paths.video_devices);
            let mailbox = Arc::new(Shared::new(Mailbox::initial(mic_unchecked, cam_unchecked)));
            let stop = Arc::new(Flag::new().unwrap());
            let shared = Arc::clone(&mailbox);
            let stop_flag = Arc::clone(&stop);
            let handle = thread::spawn(move || observe(&paths, &shared, Some(&stop_flag)));
            Self {
                mailbox,
                stop,
                handle: Some(handle),
            }
        }

        fn start_microphones(sound_devices: PathBuf, sound_status: PathBuf) -> Self {
            let root = sound_devices
                .parent()
                .expect("test sound devices dir has parent")
                .to_path_buf();
            Self::start_paths(Paths {
                sound_devices,
                sound_status,
                video_class: root.join("missing-video-class"),
                video_devices: root.clone(),
                video_core: root.join("missing-videodev"),
            })
        }

        fn start_cameras(
            video_class: PathBuf,
            video_devices: PathBuf,
            video_core: PathBuf,
        ) -> Self {
            let root = video_devices
                .parent()
                .expect("test video devices dir has parent")
                .to_path_buf();
            Self::start_paths(Paths {
                sound_devices: root.join("missing-snd"),
                sound_status: root.join("missing-asound"),
                video_class,
                video_devices,
                video_core,
            })
        }

        fn wait_for(&self, mut condition: impl FnMut(&Mailbox) -> bool) -> Mailbox {
            let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
            let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
            *self
                .mailbox
                .wait_until(&bound, |state| condition(state))
                .expect("observer mailbox reaches expected state")
        }

        fn take_microphones(&self) -> OpenMicrophones {
            self.mailbox.update(|state| {
                let taken = state.microphones;
                state.microphones.opened = false;
                taken
            })
        }

        fn take_cameras(&self) -> OpenCameras {
            self.mailbox.update(|state| {
                let taken = state.cameras;
                state.cameras.opened = false;
                taken
            })
        }

        fn stop_and_join(&mut self) {
            self.stop.raise();
            if let Some(handle) = self.handle.take() {
                handle.join().unwrap();
            }
        }
    }

    impl Drop for TestObserver {
        fn drop(&mut self) {
            self.stop_and_join();
        }
    }

    #[test]
    fn look_reads_capture_substream_status_and_handles_missing_or_unreadable_entries() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            look_microphones(&root.path().join("missing")),
            Look::default()
        );

        let closed = root.path().join("closed");
        write_status(&closed, "card0/pcm0c/sub0/status", "closed\n");
        assert_eq!(look_microphones(&closed), Look::default());

        let running = root.path().join("running");
        write_status(
            &running,
            "card0/pcm0c/sub0/status",
            "state: RUNNING\nowner_pid : 1234\n",
        );
        assert_eq!(
            look_microphones(&running),
            Look {
                open: true,
                unchecked: false
            }
        );

        let second = root.path().join("second");
        write_status(&second, "card1/pcm2c/sub0/status", "closed\n");
        write_status(&second, "card1/pcm2c/sub1/status", "state: PREPARED\n");
        assert_eq!(
            look_microphones(&second),
            Look {
                open: true,
                unchecked: false
            }
        );

        let playback = root.path().join("playback");
        write_status(&playback, "card0/pcm0p/sub0/status", "state: RUNNING\n");
        assert_eq!(look_microphones(&playback), Look::default());

        let missing_status = root.path().join("missing-status");
        fs::create_dir_all(missing_status.join("card0/pcm0c/sub0")).unwrap();
        assert_eq!(
            look_microphones(&missing_status),
            Look {
                open: false,
                unchecked: true
            }
        );
        let missing_sub = root.path().join("missing-sub");
        fs::create_dir_all(missing_sub.join("card0/pcm0c")).unwrap();
        assert_eq!(
            look_microphones(&missing_sub),
            Look {
                open: false,
                unchecked: true
            }
        );

        let lookalikes = root.path().join("lookalikes");
        write_status(&lookalikes, "card0/pcm0cx/sub0/status", "state: RUNNING\n");
        write_status(&lookalikes, "card0/pcmc/sub0/status", "state: RUNNING\n");
        write_status(&lookalikes, "cards/pcm0c/sub0/status", "state: RUNNING\n");
        write_status(&lookalikes, "card0a/pcm0c/sub0/status", "state: RUNNING\n");
        assert_eq!(look_microphones(&lookalikes), Look::default());

        let not_a_dir = root.path().join("not-a-dir");
        seeddesk_atomic_file::write(&not_a_dir, "file").unwrap();
        assert_eq!(
            look_microphones(&not_a_dir),
            Look {
                open: false,
                unchecked: true
            }
        );

        assert!(!initial_microphone_unchecked(&root.path().join("missing")));
        assert!(!initial_microphone_unchecked(&playback));
        assert!(!initial_microphone_unchecked(&lookalikes));
        assert!(initial_microphone_unchecked(&closed));
        assert!(initial_microphone_unchecked(&not_a_dir));
    }

    #[test]
    fn a_look_never_announces_itself_on_the_watched_devices_folder() {
        let root = tempfile::tempdir().unwrap();
        let devices = root.path().join("snd");
        let status = root.path().join("asound");
        fs::create_dir(&devices).unwrap();
        seeddesk_atomic_file::write(devices.join("pcmC0D0c"), "node").unwrap();
        write_status(&status, "card0/pcm0c/sub0/status", "closed\n");

        let changes = Changes::new().unwrap();
        let _key = changes.watch_opens_key(&devices).unwrap();
        assert_eq!(look_microphones(&status), Look::default());
        assert!(
            changes.take().unwrap().is_empty(),
            "looking at status must not touch or list the watched devices folder"
        );
    }

    #[test]
    fn heard_classifies_openings_closes_other_nodes_overflow_and_rewatch_events() {
        let devices = Some(MicWatch::Devices(7));
        let parent = Some(MicWatch::Parent(9));
        let name = Some(OsStr::new("snd"));

        assert_eq!(
            mic_heard(&[change(7, Some("pcmC0D0c"), false, true)], devices, name),
            MicHeard::Opened
        );
        assert_eq!(
            mic_heard(&[change(7, Some("pcmC0D0c"), false, false)], devices, name),
            MicHeard::Nothing
        );

        assert_eq!(
            mic_heard(
                &[
                    change(7, Some("pcmC0D0p"), false, true),
                    change(7, Some("controlC0"), false, true),
                    change(7, Some("midiC0D0"), false, true),
                    change(7, None, false, true),
                ],
                devices,
                name
            ),
            MicHeard::Nothing
        );

        assert_eq!(
            mic_heard(
                &[
                    change(7, Some("pcmC0D0p"), false, true),
                    change(7, Some("pcmC1D2c"), false, true),
                ],
                devices,
                name
            ),
            MicHeard::Opened
        );

        // Lost events (queue overflow, key < 0).
        assert_eq!(
            mic_heard(&[change(-1, None, true, false)], devices, name),
            MicHeard::Opened
        );

        assert_eq!(
            mic_heard(&[change(7, None, true, false)], devices, name),
            MicHeard::Rewatch
        );
        assert_eq!(
            mic_heard(&[change(99, None, true, false)], devices, name),
            MicHeard::Nothing
        );

        let mut appeared = change(9, Some("snd"), false, false);
        appeared.created = true;
        assert_eq!(mic_heard(&[appeared], parent, name), MicHeard::Rewatch);
        let mut other = change(9, Some("other"), false, false);
        other.created = true;
        assert_eq!(mic_heard(&[other], parent, name), MicHeard::Nothing);
        assert_eq!(
            mic_heard(&[change(9, None, true, false)], parent, name),
            MicHeard::Rewatch
        );
    }

    #[test]
    fn observer_thread_reports_brief_openings_and_clears_opened_on_second_take() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let _clock = HarnessClock::install(root.path());
        let devices = root.path().join("snd");
        let status = root.path().join("asound");
        fs::create_dir(&devices).unwrap();
        let node = devices.join("pcmC0D0c");
        seeddesk_atomic_file::write(&node, "node").unwrap();
        write_status(&status, "card0/pcm0c/sub0/status", "closed\n");

        let observer = TestObserver::start_microphones(devices, status);
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert_eq!(initial.microphones, OpenMicrophones::default());

        drop(fs::File::open(&node).unwrap());

        observer.wait_for(|state| state.microphones.opened);
        let first = observer.take_microphones();
        assert!(first.opened);
        assert!(first.open);
        assert!(!first.unchecked);

        let second = observer.take_microphones();
        assert!(!second.opened);
    }

    #[test]
    fn observer_thread_opening_and_close_do_not_bring_the_look_forward() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(root.path());
        let devices = root.path().join("snd");
        let status = root.path().join("asound");
        fs::create_dir(&devices).unwrap();
        let node = devices.join("pcmC0D0c");
        seeddesk_atomic_file::write(&node, "node").unwrap();
        write_status(&status, "card0/pcm0c/sub0/status", "closed\n");

        let observer = TestObserver::start_microphones(devices, status);
        let initial = observer.wait_for(|state| state.looks >= 1);
        let looks_before = initial.looks;

        drop(fs::File::open(&node).unwrap());
        observer.wait_for(|state| state.microphones.opened);

        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(
            clock.still_waiting_on(LOOK_TIMER, &bound),
            "opening and closing a capture node must keep waiting on the same 1 s timer"
        );
        assert_eq!(observer.mailbox.lock().looks, looks_before);
    }

    #[test]
    fn observer_thread_waits_for_the_one_second_timer_to_clear_or_discover_unannounced_status_changes(
    ) {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(root.path());
        let devices = root.path().join("snd");
        let status = root.path().join("asound");
        fs::create_dir(&devices).unwrap();
        let playback = devices.join("pcmC0D0p");
        seeddesk_atomic_file::write(&playback, "node").unwrap();
        write_status(&status, "card0/pcm0c/sub0/status", "state: RUNNING\n");

        let observer = TestObserver::start_microphones(devices, status.clone());
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert!(initial.microphones.open);
        assert!(!initial.microphones.opened);
        let looks_after_open = initial.looks;

        write_status(&status, "card0/pcm0c/sub0/status", "closed\n");
        drop(fs::File::open(&playback).unwrap());

        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(clock.still_waiting_on(LOOK_TIMER, &bound));
        assert!(observer.mailbox.lock().microphones.open);
        assert_eq!(observer.mailbox.lock().looks, looks_after_open);

        clock.advance(LOOK_INTERVAL);
        let closed = observer.wait_for(|state| state.looks > looks_after_open);
        assert_eq!(closed.microphones, OpenMicrophones::default());

        write_status(&status, "card0/pcm0c/sub0/status", "state: RUNNING\n");
        assert!(clock.still_waiting_on(LOOK_TIMER, &bound));
        assert!(!observer.mailbox.lock().microphones.open);

        clock.advance(LOOK_INTERVAL);
        let reopened = observer.wait_for(|state| state.looks > closed.looks);
        assert!(reopened.microphones.open);
        assert!(!reopened.microphones.opened);
        assert!(!reopened.microphones.unchecked);
    }

    #[test]
    fn observer_thread_follows_appearing_removed_and_unwatchable_device_folders() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(root.path());
        let devices = root.path().join("snd");
        let status = root.path().join("asound");

        let observer = TestObserver::start_microphones(devices.clone(), status.clone());
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert_eq!(initial.microphones, OpenMicrophones::default());

        fs::create_dir(&devices).unwrap();
        let appeared = observer.wait_for(|state| state.looks > initial.looks);
        assert!(appeared.microphones.opened);
        assert!(!appeared.microphones.open);
        assert!(!appeared.microphones.unchecked);
        let _ = observer.take_microphones();

        let node = devices.join("pcmC0D0c");
        seeddesk_atomic_file::write(&node, "node").unwrap();
        drop(fs::File::open(&node).unwrap());
        observer.wait_for(|state| state.microphones.opened);
        let _ = observer.take_microphones();

        fs::remove_dir_all(&devices).unwrap();
        let removed = observer.wait_for(|state| state.looks > appeared.looks);
        assert!(removed.microphones.opened);
        assert!(!removed.microphones.open);
        assert!(!removed.microphones.unchecked);

        seeddesk_atomic_file::write(&devices, "not a directory").unwrap();
        let unwatchable = observer.wait_for(|state| state.looks > removed.looks);
        assert!(unwatchable.microphones.unchecked);

        fs::remove_file(&devices).unwrap();
        fs::create_dir(&devices).unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(clock.still_waiting_on(LOOK_TIMER, &bound));
        clock.advance(LOOK_INTERVAL);
        let recovered = observer.wait_for(|state| state.looks > unwatchable.looks);
        assert!(!recovered.microphones.unchecked);
    }

    #[test]
    fn observer_thread_marks_unchecked_when_it_ends() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let _clock = HarnessClock::install(root.path());
        let devices = root.path().join("snd");
        let status = root.path().join("asound");
        fs::create_dir(&devices).unwrap();

        let mut observer = TestObserver::start_microphones(devices, status);
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert!(!initial.microphones.unchecked);
        assert!(!initial.cameras.unchecked);

        observer.stop_and_join();
        assert!(observer.take_microphones().unchecked);
        assert!(observer.take_cameras().unchecked);
    }

    #[test]
    fn cameras_and_look_handle_missing_filtered_open_closed_and_malformed_entries() {
        let root = tempfile::tempdir().unwrap();
        let devices = root.path().join("dev");
        fs::create_dir(&devices).unwrap();

        assert_eq!(
            cameras(&root.path().join("missing"), &devices).unwrap(),
            Vec::<OsString>::new()
        );
        assert!(!initial_camera_unchecked(
            &root.path().join("missing"),
            &devices
        ));

        let class = root.path().join("video4linux");
        fs::create_dir(&class).unwrap();
        fs::create_dir(class.join("video0")).unwrap();
        fs::create_dir(class.join("v4l-subdev0")).unwrap();
        seeddesk_atomic_file::write(devices.join("v4l-subdev0"), "subdev").unwrap();
        assert_eq!(cameras(&class, &devices).unwrap(), Vec::<OsString>::new());
        assert!(!initial_camera_unchecked(&class, &devices));

        seeddesk_atomic_file::write(devices.join("video0"), "cam").unwrap();
        assert_eq!(
            cameras(&class, &devices).unwrap(),
            vec![OsString::from("video0")]
        );
        assert!(initial_camera_unchecked(&class, &devices));

        // `refcnt` equal to holders: closed.
        let closed_core = root.path().join("core-closed");
        write_videodev(&closed_core, "2\n", &["uvcvideo", "v4l2_async"]);
        assert_eq!(look_cameras(&closed_core), Look::default());

        // `refcnt` one more than holders: open.
        let open_core = root.path().join("core-open");
        write_videodev(&open_core, "3\n", &["uvcvideo", "v4l2_async"]);
        assert_eq!(
            look_cameras(&open_core),
            Look {
                open: true,
                unchecked: false
            }
        );

        // Missing core folder (built-in video core) and missing `refcnt`: unchecked.
        assert_eq!(
            look_cameras(&root.path().join("core-missing")),
            Look {
                open: false,
                unchecked: true
            }
        );
        let no_refcnt = root.path().join("core-no-refcnt");
        fs::create_dir_all(no_refcnt.join("holders")).unwrap();
        assert_eq!(
            look_cameras(&no_refcnt),
            Look {
                open: false,
                unchecked: true
            }
        );

        for bad in ["abc\n", "-1\n", "\n"] {
            let malformed = root.path().join("core-bad");
            write_videodev(&malformed, bad, &[]);
            assert_eq!(
                look_cameras(&malformed),
                Look {
                    open: false,
                    unchecked: true
                },
                "malformed refcnt {bad:?}"
            );
        }
    }

    #[test]
    fn camera_heard_classifies_openings_closes_video_names_overflow_and_retired_keys() {
        let dir = Some(10);
        let mut files = BTreeMap::from([(20, OsString::from("video0"))]);

        assert_eq!(
            camera_heard(&[change(20, None, false, true)], dir, &mut files),
            CameraHeard::Opened
        );
        assert_eq!(
            camera_heard(&[change(20, None, false, false)], dir, &mut files),
            CameraHeard::Nothing
        );
        assert_eq!(
            camera_heard(
                &[
                    change(20, None, false, true),
                    change(20, None, false, false)
                ],
                dir,
                &mut files
            ),
            CameraHeard::Opened
        );

        let mut created = change(10, Some("video1"), false, false);
        created.created = true;
        assert_eq!(
            camera_heard(&[created], dir, &mut files),
            CameraHeard::Rewatch {
                mark_opened: true,
                dir_invalidated: false,
            }
        );
        let mut moved_in = change(10, Some("video2"), false, false);
        moved_in.settled = true;
        assert_eq!(
            camera_heard(&[moved_in], dir, &mut files),
            CameraHeard::Rewatch {
                mark_opened: true,
                dir_invalidated: false,
            }
        );

        let mut removed = change(10, Some("video0"), false, false);
        removed.removed = true;
        assert_eq!(
            camera_heard(&[removed.clone()], dir, &mut files),
            CameraHeard::Rewatch {
                mark_opened: false,
                dir_invalidated: false,
            }
        );
        assert_eq!(
            camera_heard(&[removed, change(20, None, false, true)], dir, &mut files),
            CameraHeard::Rewatch {
                mark_opened: true,
                dir_invalidated: false,
            }
        );

        let mut other = change(10, Some("null"), false, false);
        other.created = true;
        let mut subdev = change(10, Some("v4l-subdev0"), false, false);
        subdev.created = true;
        assert_eq!(
            camera_heard(
                &[other, subdev, change(99, None, false, true)],
                dir,
                &mut files
            ),
            CameraHeard::Nothing
        );

        // Lost events (key < 0) and invalidated folder watch -> Rewatch.
        assert_eq!(
            camera_heard(&[change(-1, None, true, false)], dir, &mut files),
            CameraHeard::Rewatch {
                mark_opened: true,
                dir_invalidated: false,
            }
        );
        assert_eq!(
            camera_heard(&[change(10, None, true, false)], dir, &mut files),
            CameraHeard::Rewatch {
                mark_opened: true,
                dir_invalidated: true,
            }
        );

        assert_eq!(
            camera_heard(&[change(20, None, true, false)], dir, &mut files),
            CameraHeard::Nothing
        );
        assert!(!files.contains_key(&20));
    }

    #[test]
    fn camera_observer_thread_tracks_openings_refcnt_new_devices_timer_and_silent_looks() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(root.path());
        let class = root.path().join("video4linux");
        let devices = root.path().join("dev");
        let core = root.path().join("videodev");
        fs::create_dir(&class).unwrap();
        fs::create_dir(&devices).unwrap();
        fs::create_dir(class.join("video0")).unwrap();
        let video0 = devices.join("video0");
        seeddesk_atomic_file::write(&video0, "cam0").unwrap();
        write_videodev(&core, "1\n", &["uvcvideo"]);

        let observer = TestObserver::start_cameras(class.clone(), devices.clone(), core.clone());
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert_eq!(initial.cameras, OpenCameras::default());
        let looks_after_initial = initial.looks;

        // Install a watch on the class folder AFTER the first scan so we can
        // prove later 1 s looks never list `/sys/class/video4linux`.
        let class_watch = Changes::new().unwrap();
        let _class_key = class_watch.watch_opens_key(&class).unwrap();

        drop(fs::File::open(&video0).unwrap());
        observer.wait_for(|state| state.cameras.opened);
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        assert!(
            clock.still_waiting_on(LOOK_TIMER, &bound),
            "opening and closing a camera device must not move the 1 s look forward"
        );
        assert_eq!(observer.mailbox.lock().looks, looks_after_initial);
        let first = observer.take_cameras();
        assert!(first.opened && first.open && !first.unchecked);
        assert!(!observer.take_cameras().opened);

        clock.advance(LOOK_INTERVAL);
        let after_look = observer.wait_for(|state| state.looks > looks_after_initial);
        assert_eq!(after_look.cameras, OpenCameras::default());
        assert!(
            class_watch.take().unwrap().is_empty(),
            "a round's look must not list the video4linux class folder"
        );

        write_videodev(&core, "2\n", &["uvcvideo"]);
        assert!(clock.still_waiting_on(LOOK_TIMER, &bound));
        assert!(!observer.mailbox.lock().cameras.open);
        clock.advance(LOOK_INTERVAL);
        let refcnt_open = observer.wait_for(|state| state.looks > after_look.looks);
        assert!(refcnt_open.cameras.open && !refcnt_open.cameras.opened);

        // With unrelated changes arriving continuously past the deadline, the
        // next look still runs on time and clears `open`.
        write_videodev(&core, "1\n", &["uvcvideo"]);
        assert!(clock.still_waiting_on(LOOK_TIMER, &bound));
        let other = devices.join("unrelated");
        let done = std::sync::atomic::AtomicBool::new(false);
        let past_end = thread::scope(|scope| {
            let churn = scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = fs::create_dir(&other);
                    let _ = fs::remove_dir(&other);
                }
            });
            clock.advance(LOOK_INTERVAL);
            let snapshot = observer.wait_for(|state| state.looks > refcnt_open.looks);
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            churn.join().unwrap();
            snapshot
        });
        assert!(!past_end.cameras.open);
        assert!(!past_end.cameras.opened);

        fs::create_dir(class.join("video1")).unwrap();
        let video1 = devices.join("video1");
        seeddesk_atomic_file::write(&video1, "cam1").unwrap();
        let added = observer.wait_for(|state| state.looks > past_end.looks);
        assert!(added.cameras.opened);
        let _ = observer.take_cameras();

        drop(fs::File::open(&video1).unwrap());
        observer.wait_for(|state| state.cameras.opened);
        assert!(observer.take_cameras().opened);
    }

    #[test]
    fn shared_dev_parent_watch_survives_sound_folder_appearing() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let _clock = HarnessClock::install(root.path());
        let dev = root.path().join("dev");
        let snd = dev.join("snd");
        let class = root.path().join("video4linux");
        let core = root.path().join("videodev");
        fs::create_dir(&dev).unwrap();
        fs::create_dir(&class).unwrap();
        fs::create_dir(class.join("video0")).unwrap();
        seeddesk_atomic_file::write(dev.join("video0"), "cam0").unwrap();
        write_videodev(&core, "1\n", &["uvcvideo"]);

        // Both microphones (watching parent `/dev` because `/dev/snd` is absent)
        // and cameras (watching `/dev`) share the same inotify descriptor.
        let observer = TestObserver::start_paths(Paths {
            sound_devices: snd.clone(),
            sound_status: root.path().join("asound"),
            video_class: class.clone(),
            video_devices: dev.clone(),
            video_core: core,
        });
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert_eq!(initial.microphones, OpenMicrophones::default());
        assert_eq!(initial.cameras, OpenCameras::default());

        // `/dev/snd` appears: microphones switch from Parent to Devices without
        // dropping cameras' `/dev` watch.
        fs::create_dir(&snd).unwrap();
        let after_snd = observer.wait_for(|state| state.looks > initial.looks);
        assert!(after_snd.microphones.opened);
        let _ = observer.take_microphones();
        let _ = observer.take_cameras();

        fs::create_dir(class.join("video1")).unwrap();
        seeddesk_atomic_file::write(dev.join("video1"), "cam1").unwrap();
        let after_cam = observer.wait_for(|state| state.looks > after_snd.looks);
        assert!(after_cam.cameras.opened);
    }

    #[test]
    fn host_kernel_fixture_paths_start_and_observe_quiet_without_live_host_devices() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let _clock = HarnessClock::install(root.path());
        let fixture = root.path().join("host-kernel");
        fs::create_dir_all(fixture.join("dev")).unwrap();

        let production = Paths::from_root(Path::new("/"));
        assert_eq!(production.sound_devices, Path::new("/dev/snd"));
        assert_eq!(production.sound_status, Path::new("/proc/asound"));
        assert_eq!(production.video_class, Path::new("/sys/class/video4linux"));
        assert_eq!(production.video_devices, Path::new("/dev"));
        assert_eq!(production.video_core, Path::new("/sys/module/videodev"));

        let paths = Paths::from_root(&fixture);
        assert_eq!(paths.sound_devices, fixture.join("dev/snd"));
        assert_eq!(paths.sound_status, fixture.join("proc/asound"));
        assert_eq!(paths.video_class, fixture.join("sys/class/video4linux"));
        assert_eq!(paths.video_devices, fixture.join("dev"));
        assert_eq!(paths.video_core, fixture.join("sys/module/videodev"));
        assert!(!initial_microphone_unchecked(&paths.sound_status));
        assert!(!initial_camera_unchecked(
            &paths.video_class,
            &paths.video_devices
        ));

        let observer = TestObserver::start_paths(paths);
        let initial = observer.wait_for(|state| state.looks >= 1);
        assert_eq!(initial.microphones, OpenMicrophones::default());
        assert_eq!(initial.cameras, OpenCameras::default());
    }
}
